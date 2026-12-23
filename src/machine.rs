//! The state machine behind both parsers.
//!
//! It looks at one buffer at a time and keeps no reference to it. When a token is cut off by the
//! buffer's end it asks for more, and the caller tries again with the same bytes and some new ones.

use crate::error::{Error, ErrorKind};
use crate::stack::Stack;
use crate::vector::{digit_mask, last_digit_mask, short_text, skip_text, DIGITS, HALF, WIDTH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    BeginObject,
    EndObject,
    BeginArray,
    EndArray,
    Key,
    String,
    Number,
    True,
    False,
    Null,
}

/// A token's place in the buffer. A string's leaves out its quotes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    /// Whether a string has escapes, or a number is an integer.
    pub flag: bool,
}

/// A token that was found ahead of time, and how many containers are open after it.
#[derive(Clone, Copy)]
pub(crate) struct Placed {
    pub token: Token,
    pub depth: usize,
}

impl Placed {
    pub const NONE: Placed =
        Placed { token: Token { kind: Kind::Null, start: 0, end: 0, flag: false }, depth: 0 };
}

/// How many tokens `batch` finds at a time.
pub(crate) const BATCH: usize = 64;

/// `batch` stops this close to the buffer's end, so that it can look at a quote, `HALF` bytes and what
/// follows without asking whether they are there.
pub(crate) const MARGIN: usize = 24;

pub(crate) enum Step {
    Token(Token),
    NeedMore,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Value,
    ValueOrEnd,
    Key,
    KeyOrEnd,
    Colon,
    CommaOrEnd,
    Done,
}

pub(crate) struct Machine {
    state: State,
    open: Stack,
    max_depth: usize,
    /// Whether another document may follow the first.
    many: bool,
    /// Whether the input is known to be UTF-8.
    trusted: bool,
    /// How far into an unfinished string the last step got, so that no byte is scanned twice.
    scanned: usize,
    escaped: bool,
    non_ascii: bool,
}

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGHS: u64 = 0x8080_8080_8080_8080;

impl Machine {
    pub fn new(trusted: bool) -> Machine {
        Machine {
            state: State::Value,
            open: Stack::new(),
            max_depth: usize::MAX,
            many: false,
            trusted,
            scanned: 0,
            escaped: false,
            non_ascii: false,
        }
    }

    pub fn set_max_depth(&mut self, limit: usize) {
        self.max_depth = limit;
    }

    pub fn allow_many(&mut self) {
        self.many = true;
    }

    pub fn depth(&self) -> usize {
        self.open.depth()
    }

    /// Finds the next token at or after `*position`, and moves `*position` past it.
    ///
    /// `at_end` says that nothing follows the buffer. After `NeedMore`, the bytes before
    /// `*position` are no longer needed.
    pub fn step(&mut self, buffer: &[u8], position: &mut usize, at_end: bool) -> Result<Step, Error> {
        // Locals, so that the loop doesn't go through memory.
        let mut at = *position;
        let mut state = self.state;
        loop {
            if at < buffer.len() && buffer[at] <= b' ' {
                at = skip_space(buffer, at);
            }
            if at == buffer.len() {
                *position = at;
                self.state = state;
                return if !at_end {
                    Ok(Step::NeedMore)
                } else if self.state == State::Done || self.between_documents() {
                    Ok(Step::End)
                } else {
                    fail(ErrorKind::UnexpectedEnd, at)
                };
            }

            let byte = buffer[at];
            match state {
                State::Colon => {
                    if byte != b':' {
                        return fail(ErrorKind::UnexpectedByte, at);
                    }
                    state = State::Value;
                    at += 1;
                }
                State::CommaOrEnd => {
                    if byte == b',' {
                        state = if self.open.in_object() { State::Key } else { State::Value };
                        at += 1;
                    } else {
                        return self.close(buffer, at, position);
                    }
                }
                State::Key | State::KeyOrEnd => {
                    if byte == b'"' {
                        *position = at;
                        self.state = state;
                        return self.string(buffer, position, at_end, Kind::Key);
                    }
                    if state == State::KeyOrEnd {
                        return self.close(buffer, at, position);
                    }
                    return fail(ErrorKind::UnexpectedByte, at);
                }
                State::Value | State::ValueOrEnd => {
                    *position = at;
                    self.state = state;
                    return match byte {
                        b'"' => self.string(buffer, position, at_end, Kind::String),
                        b'{' => self.begin(true, at, position),
                        b'[' => self.begin(false, at, position),
                        b'-' | b'0'..=b'9' => self.number(buffer, position, at_end),
                        b't' => self.word(buffer, position, at_end, b"true", Kind::True),
                        b'f' => self.word(buffer, position, at_end, b"false", Kind::False),
                        b'n' => self.word(buffer, position, at_end, b"null", Kind::Null),
                        b']' if state == State::ValueOrEnd => self.close(buffer, at, position),
                        _ => fail(ErrorKind::UnexpectedByte, at),
                    };
                }
                State::Done => {
                    if !self.many {
                        return fail(ErrorKind::TrailingData, at);
                    }
                    state = State::Value;
                }
            }
        }
    }

    /// Finds up to `BATCH` tokens at once, and says how many.
    ///
    /// It does what repeated calls of `step` do, but keeps its place in registers. What is common has
    /// a short path here, and `step` does the rest. It stops near the buffer's end, and before
    /// anything that is cut off or wrong.
    #[inline(never)]
    pub fn batch(
        &mut self,
        buffer: &[u8],
        position: &mut usize,
        at_end: bool,
        tokens: &mut [Placed; BATCH],
    ) -> usize {
        // `step` knows how to go on inside a string that was cut off.
        if self.scanned != 0 || buffer.len() < MARGIN {
            return 0;
        }
        let limit = buffer.len() - MARGIN;
        let mut count = 0;
        let mut at = *position;
        let mut state = self.state;
        let mut depth = self.open.depth();
        'next: while count < BATCH && at <= limit {
            'usual: {
                let mut byte = buffer[at];
                if state == State::CommaOrEnd {
                    let object = self.open.in_object();
                    if byte == b',' {
                        state = if object { State::Key } else { State::Value };
                        at += 1;
                        byte = buffer[at];
                    } else if byte == (if object { b'}' } else { b']' }) {
                        self.open.pop();
                        depth -= 1;
                        let kind = if object { Kind::EndObject } else { Kind::EndArray };
                        tokens[count] = Placed { token: Token { kind, start: at, end: at + 1, flag: false }, depth };
                        count += 1;
                        at += 1;
                        state = if depth == 0 { State::Done } else { State::CommaOrEnd };
                        continue 'next;
                    } else if byte > b' ' {
                        break 'usual;
                    }
                }
                if byte <= b' ' {
                    // One space or line break is quicker to pass here.
                    let single = is_space(byte) && buffer[at + 1] > b' ';
                    let next = if single { at + 1 } else { skip_space(buffer, at) };
                    if next == at {
                        break 'usual;
                    }
                    at = next;
                    continue 'next;
                }

                if state == State::Key || state == State::KeyOrEnd {
                    if byte != b'"' {
                        break 'usual;
                    }
                    let start = at + 1;
                    let size = short_text(buffer, start);
                    if size == HALF {
                        break 'usual;
                    }
                    let end = start + size;
                    tokens[count] = Placed { token: Token { kind: Kind::Key, start, end, flag: false }, depth };
                    count += 1;
                    at = end + 1;
                    state = State::Colon;
                    if buffer[at] != b':' {
                        continue 'next;
                    }
                    at += 1;
                    state = State::Value;
                    // Go straight on to the value, if there is room for it.
                    if count == BATCH || at > limit || buffer[at] <= b' ' {
                        continue 'next;
                    }
                    byte = buffer[at];
                } else if state == State::Colon || (state == State::Done && !self.many) {
                    break 'usual;
                }

                let token;
                if byte == b'"' {
                    let start = at + 1;
                    let size = short_text(buffer, start);
                    if size == HALF {
                        break 'usual;
                    }
                    token = Token { kind: Kind::String, start, end: start + size, flag: false };
                    at = start + size + 1;
                } else if byte.wrapping_sub(b'0') <= 9 || byte == b'-' {
                    let Some((size, integer)) = plain_number(buffer, at) else {
                        break 'usual;
                    };
                    token = Token { kind: Kind::Number, start: at, end: at + size, flag: integer };
                    at += size;
                } else if byte == b'{' || byte == b'[' {
                    if depth >= self.max_depth {
                        break 'usual;
                    }
                    let object = byte == b'{';
                    self.open.push(object);
                    depth += 1;
                    let kind = if object { Kind::BeginObject } else { Kind::BeginArray };
                    tokens[count] = Placed { token: Token { kind, start: at, end: at + 1, flag: false }, depth };
                    count += 1;
                    at += 1;
                    state = if object { State::KeyOrEnd } else { State::ValueOrEnd };
                    continue 'next;
                } else {
                    let word = load(buffer, at) as u32;
                    let (kind, size) = if word == u32::from_le_bytes(*b"true") {
                        (Kind::True, 4)
                    } else if word == u32::from_le_bytes(*b"null") {
                        (Kind::Null, 4)
                    } else if word == u32::from_le_bytes(*b"fals") && buffer[at + 4] == b'e' {
                        (Kind::False, 5)
                    } else {
                        break 'usual;
                    };
                    token = Token { kind, start: at, end: at + size, flag: false };
                    at += size;
                }
                tokens[count] = Placed { token, depth };
                count += 1;
                state = if depth == 0 { State::Done } else { State::CommaOrEnd };
                continue 'next;
            }

            *position = at;
            self.state = state;
            let Some(token) = self.unusual(buffer, position, at_end) else {
                return count;
            };
            at = *position;
            state = self.state;
            depth = self.open.depth();
            tokens[count] = Placed { token, depth };
            count += 1;
        }
        *position = at;
        self.state = state;
        count
    }

    /// The next token, if there is one. Anything else comes up again in the next `step`.
    #[inline(never)]
    fn unusual(&mut self, buffer: &[u8], position: &mut usize, at_end: bool) -> Option<Token> {
        // Mostly this is a string that isn't short.
        let step = match self.state {
            State::Key | State::KeyOrEnd if buffer[*position] == b'"' => {
                self.long_string(buffer, position, at_end, Kind::Key)
            }
            State::Value | State::ValueOrEnd if buffer[*position] == b'"' => {
                self.long_string(buffer, position, at_end, Kind::String)
            }
            _ => self.step(buffer, position, at_end),
        };
        match step {
            Ok(Step::Token(token)) => Some(token),
            _ => None,
        }
    }

    /// Whether the input may end before the next document has begun.
    fn between_documents(&self) -> bool {
        self.many && self.state == State::Value && self.open.depth() == 0
    }

    /// Moves past a key that ends at `at`, and past the colon if it comes right after.
    #[inline(always)]
    fn after_key(&mut self, buffer: &[u8], at: usize, position: &mut usize) {
        let next = at < buffer.len() && buffer[at] == b':';
        self.state = if next { State::Value } else { State::Colon };
        *position = at + next as usize;
    }

    /// Moves past a value that ends at `at`, and past the comma if one comes right after.
    #[inline(always)]
    fn after_value(&mut self, buffer: &[u8], at: usize, position: &mut usize) {
        *position = at;
        if self.open.depth() == 0 {
            self.state = State::Done;
        } else if at < buffer.len() && buffer[at] == b',' {
            self.state = if self.open.in_object() { State::Key } else { State::Value };
            *position = at + 1;
        } else {
            self.state = State::CommaOrEnd;
        }
    }

    #[inline(never)]
    fn begin(&mut self, object: bool, at: usize, position: &mut usize) -> Result<Step, Error> {
        if self.open.depth() >= self.max_depth {
            return fail(ErrorKind::TooDeep, at);
        }
        self.open.push(object);
        self.state = if object { State::KeyOrEnd } else { State::ValueOrEnd };
        *position = at + 1;
        let kind = if object { Kind::BeginObject } else { Kind::BeginArray };
        Ok(Step::Token(Token { kind, start: at, end: at + 1, flag: false }))
    }

    #[inline(never)]
    fn close(&mut self, buffer: &[u8], at: usize, position: &mut usize) -> Result<Step, Error> {
        let object = self.open.in_object();
        let expected = if object { b'}' } else { b']' };
        if buffer[at] != expected {
            return fail(ErrorKind::UnexpectedByte, at);
        }
        let kind = if object { Kind::EndObject } else { Kind::EndArray };
        self.open.pop();
        self.after_value(buffer, at + 1, position);
        Ok(Step::Token(Token { kind, start: at, end: at + 1, flag: false }))
    }

    fn word(
        &mut self,
        buffer: &[u8],
        position: &mut usize,
        at_end: bool,
        word: &[u8],
        kind: Kind,
    ) -> Result<Step, Error> {
        let start = *position;
        let mut i = 0;
        while i < word.len() {
            if start + i == buffer.len() {
                return cut_off(at_end, buffer.len());
            }
            if buffer[start + i] != word[i] {
                return fail(ErrorKind::UnexpectedByte, start + i);
            }
            i += 1;
        }
        self.after_value(buffer, start + i, position);
        Ok(Step::Token(Token { kind, start, end: start + i, flag: false }))
    }

    #[inline(always)]
    fn number(&mut self, buffer: &[u8], position: &mut usize, at_end: bool) -> Result<Step, Error> {
        let start = *position;
        if let Some((size, integer)) = plain_number(buffer, start) {
            self.after_value(buffer, start + size, position);
            return Ok(Step::Token(Token { kind: Kind::Number, start, end: start + size, flag: integer }));
        }
        self.long_number(buffer, position, at_end)
    }

    /// Any number, a byte at a time.
    #[inline(never)]
    fn long_number(&mut self, buffer: &[u8], position: &mut usize, at_end: bool) -> Result<Step, Error> {
        let start = *position;
        if let Some((size, integer)) = last_number(buffer, start) {
            self.after_value(buffer, start + size, position);
            return Ok(Step::Token(Token { kind: Kind::Number, start, end: start + size, flag: integer }));
        }
        let mut at = start;
        let mut integer = true;
        if buffer[at] == b'-' {
            at += 1;
        }
        let whole = at;
        at = digits(buffer, at);
        if at == whole {
            return bad_number(buffer, at, at_end);
        }
        if buffer[whole] == b'0' && at > whole + 1 {
            return fail(ErrorKind::InvalidNumber, whole + 1);
        }
        if at < buffer.len() && buffer[at] == b'.' {
            integer = false;
            let fraction = at + 1;
            at = digits(buffer, fraction);
            if at == fraction {
                return bad_number(buffer, at, at_end);
            }
        }
        if at < buffer.len() && (buffer[at] == b'e' || buffer[at] == b'E') {
            integer = false;
            at += 1;
            if at < buffer.len() && (buffer[at] == b'+' || buffer[at] == b'-') {
                at += 1;
            }
            let exponent = at;
            at = digits(buffer, exponent);
            if at == exponent {
                return bad_number(buffer, at, at_end);
            }
        }
        if at == buffer.len() && !at_end {
            return Ok(Step::NeedMore);
        }
        self.after_value(buffer, at, position);
        Ok(Step::Token(Token { kind: Kind::Number, start, end: at, flag: integer }))
    }

    /// A string. Most are short and plain, and their end is found with one look.
    #[inline(always)]
    fn string(
        &mut self,
        buffer: &[u8],
        position: &mut usize,
        at_end: bool,
        kind: Kind,
    ) -> Result<Step, Error> {
        let start = *position + 1;
        if buffer.len() - start >= HALF {
            let size = short_text(buffer, start);
            if size < HALF {
                // An earlier step may have been cut off inside this string.
                self.scanned = 0;
                let end = start + size;
                if kind == Kind::Key {
                    self.after_key(buffer, end + 1, position);
                } else {
                    self.after_value(buffer, end + 1, position);
                }
                return Ok(Step::Token(Token { kind, start, end, flag: false }));
            }
        }
        self.long_string(buffer, position, at_end, kind)
    }

    /// Any string.
    #[inline(never)]
    fn long_string(
        &mut self,
        buffer: &[u8],
        position: &mut usize,
        at_end: bool,
        kind: Kind,
    ) -> Result<Step, Error> {
        let start = *position + 1;
        let mut at = start + self.scanned;
        let mut escaped = self.escaped;
        let mut non_ascii = self.non_ascii;
        let length = buffer.len();
        // Most strings that come here are long.
        if length - at >= WIDTH {
            let (end, high) = skip_text(buffer, at);
            at = end;
            non_ascii |= high;
        }
        loop {
            // Skip eight bytes at a time while none of them needs a closer look, and then whole blocks.
            while length - at >= 8 {
                let word = load(buffer, at);
                non_ascii |= word & HIGHS != 0;
                let stops = stops(word);
                if stops != 0 {
                    at += (stops.trailing_zeros() / 8) as usize;
                    break;
                }
                at += 8;
                if length - at >= WIDTH {
                    let (end, high) = skip_text(buffer, at);
                    at = end;
                    non_ascii |= high;
                }
            }
            if at == length {
                return self.pause(at - start, escaped, non_ascii, at_end, length);
            }

            let byte = buffer[at];
            if byte == b'"' {
                break;
            } else if byte == b'\\' {
                let size = escape(buffer, at, at_end)?;
                if size == 0 {
                    return self.pause(at - start, true, non_ascii, at_end, length);
                }
                escaped = true;
                at += size;
            } else if byte < 0x20 {
                return fail(ErrorKind::ControlCharacter, at);
            } else {
                non_ascii |= byte >= 0x80;
                at += 1;
            }
        }

        if non_ascii && !self.trusted {
            if let Err(error) = std::str::from_utf8(&buffer[start..at]) {
                return fail(ErrorKind::InvalidUtf8, start + error.valid_up_to());
            }
        }
        if self.scanned != 0 {
            self.scanned = 0;
            self.escaped = false;
            self.non_ascii = false;
        }
        if kind == Kind::Key {
            self.after_key(buffer, at + 1, position);
        } else {
            self.after_value(buffer, at + 1, position);
        }
        Ok(Step::Token(Token { kind, start, end: at, flag: escaped }))
    }

    #[cold]
    #[inline(never)]
    fn pause(
        &mut self,
        scanned: usize,
        escaped: bool,
        non_ascii: bool,
        at_end: bool,
        length: usize,
    ) -> Result<Step, Error> {
        self.scanned = scanned;
        // With nothing scanned, neither flag can be set but by the bytes that are scanned again.
        self.escaped = escaped && scanned > 0;
        self.non_ascii = non_ascii && scanned > 0;
        cut_off(at_end, length)
    }
}

fn fail<T>(kind: ErrorKind, offset: usize) -> Result<T, Error> {
    Err(Error { kind, offset })
}

fn cut_off(at_end: bool, length: usize) -> Result<Step, Error> {
    if at_end {
        fail(ErrorKind::UnexpectedEnd, length)
    } else {
        Ok(Step::NeedMore)
    }
}

fn bad_number(buffer: &[u8], at: usize, at_end: bool) -> Result<Step, Error> {
    if at == buffer.len() {
        cut_off(at_end, at)
    } else {
        fail(ErrorKind::InvalidNumber, at)
    }
}

/// The size of a number, and whether it is an integer, if it is well-formed, short and has no
/// exponent. The rest is left to `number`.
#[inline(always)]
fn plain_number(buffer: &[u8], start: usize) -> Option<(usize, bool)> {
    if buffer.len() - start < DIGITS {
        return None;
    }
    measure(buffer, start, digit_mask(buffer, start), DIGITS)
}

/// The same near the end of the buffer, where the last number of a message is.
#[inline(always)]
fn last_number(buffer: &[u8], start: usize) -> Option<(usize, bool)> {
    if buffer.len() < DIGITS || buffer.len() - start >= DIGITS {
        return None;
    }
    measure(buffer, start, last_digit_mask(buffer, start), buffer.len() - start)
}

/// The same, given which of the next `limit` bytes are digits.
#[inline(always)]
fn measure(buffer: &[u8], start: usize, digits: u64, limit: usize) -> Option<(usize, bool)> {
    // The bits past the block count as other bytes, so every run ends inside a `u64`.
    let others = !digits;
    let whole = (buffer[start] == b'-') as usize;
    let count = (others >> whole).trailing_zeros() as usize;
    if count == 0 || (count > 1 && buffer[start + whole] == b'0') {
        return None;
    }
    let mut end = whole + count;
    if end >= limit {
        return None;
    }
    let mut integer = true;
    if buffer[start + end] == b'.' {
        integer = false;
        let count = (others >> (end + 1)).trailing_zeros() as usize;
        end += 1 + count;
        if count == 0 || end >= limit {
            return None;
        }
    }
    if buffer[start + end] | 0x20 == b'e' {
        return None;
    }
    Some((end, integer))
}

/// Moves past whitespace. Out of the way, since compact JSON has none.
#[inline(never)]
fn skip_space(buffer: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < buffer.len() && is_space(buffer[at]) {
        at += 1;
        // Indentation is a run of spaces.
        while buffer.len() - at >= 8 {
            let others = load(buffer, at) ^ (ONES * b' ' as u64);
            if others != 0 {
                at += (others.trailing_zeros() / 8) as usize;
                break;
            }
            at += 8;
        }
    }
    at
}

fn is_space(byte: u8) -> bool {
    byte <= b' ' && (byte == b' ' || byte == b'\n' || byte == b'\r' || byte == b'\t')
}

fn digits(buffer: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < buffer.len() && buffer[at] >= b'0' && buffer[at] <= b'9' {
        at += 1;
    }
    at
}

pub(crate) fn load(buffer: &[u8], at: usize) -> u64 {
    let bytes = &buffer[at..at + 8];
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// Sets the high bit of each byte that is a quote, a backslash or a control character.
///
/// A borrow can also set it for a byte above the first match, so only the lowest one counts.
pub(crate) fn stops(word: u64) -> u64 {
    let quote = word ^ (ONES * b'"' as u64);
    let slash = word ^ (ONES * b'\\' as u64);
    let quotes = quote.wrapping_sub(ONES) & !quote;
    let slashes = slash.wrapping_sub(ONES) & !slash;
    let controls = word.wrapping_sub(ONES * 0x20) & !word;
    (quotes | slashes | controls) & HIGHS
}

/// The size of the escape at `at`, or 0 if the buffer ends inside it.
fn escape(buffer: &[u8], at: usize, at_end: bool) -> Result<usize, Error> {
    let left = buffer.len() - at;
    if left < 2 {
        return Ok(0);
    }
    match buffer[at + 1] {
        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => Ok(2),
        b'u' => {
            if left < 6 {
                return Ok(0);
            }
            match hex4(buffer, at + 2) {
                None => fail(ErrorKind::InvalidEscape, at),
                Some(code) if code >= 0xDC00 && code < 0xE000 => fail(ErrorKind::InvalidEscape, at),
                Some(code) if code >= 0xD800 && code < 0xDC00 => {
                    if left < 12 {
                        // With nothing to follow, the pair can't be completed.
                        return if at_end { fail(ErrorKind::InvalidEscape, at) } else { Ok(0) };
                    }
                    if buffer[at + 6] != b'\\' || buffer[at + 7] != b'u' {
                        return fail(ErrorKind::InvalidEscape, at);
                    }
                    match hex4(buffer, at + 8) {
                        Some(low) if low >= 0xDC00 && low < 0xE000 => Ok(12),
                        _ => fail(ErrorKind::InvalidEscape, at),
                    }
                }
                Some(_) => Ok(6),
            }
        }
        _ => fail(ErrorKind::InvalidEscape, at),
    }
}

/// The value of the four hex digits at `at`.
pub(crate) fn hex4(buffer: &[u8], at: usize) -> Option<u32> {
    let mut value = 0u32;
    let mut i = 0;
    while i < 4 {
        let byte = buffer[at + i];
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        value = value * 16 + digit as u32;
        i += 1;
    }
    Some(value)
}

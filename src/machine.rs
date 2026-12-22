//! The state machine behind both parsers.
//!
//! It looks at one buffer at a time and keeps no reference to it. When a token is cut off by the
//! buffer's end it asks for more, and the caller tries again with the same bytes and some new ones.

use crate::error::{Error, ErrorKind};
use crate::stack::Stack;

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
            while at < buffer.len() && is_space(buffer[at]) {
                at += 1;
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
                        return self.close(byte, at, position);
                    }
                }
                State::Key | State::KeyOrEnd => {
                    if byte == b'"' {
                        *position = at;
                        self.state = state;
                        return self.string(buffer, position, at_end, Kind::Key);
                    }
                    if state == State::KeyOrEnd {
                        return self.close(byte, at, position);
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
                        b']' if state == State::ValueOrEnd => self.close(byte, at, position),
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

    /// Whether the input may end before the next document has begun.
    fn between_documents(&self) -> bool {
        self.many && self.state == State::Value && self.open.depth() == 0
    }

    fn after_value(&mut self) {
        self.state = if self.open.depth() == 0 { State::Done } else { State::CommaOrEnd };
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
    fn close(&mut self, byte: u8, at: usize, position: &mut usize) -> Result<Step, Error> {
        let object = self.open.in_object();
        let expected = if object { b'}' } else { b']' };
        if byte != expected {
            return fail(ErrorKind::UnexpectedByte, at);
        }
        let kind = if object { Kind::EndObject } else { Kind::EndArray };
        self.open.pop();
        self.after_value();
        *position = at + 1;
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
        *position = start + i;
        self.after_value();
        Ok(Step::Token(Token { kind, start, end: start + i, flag: false }))
    }

    fn number(&mut self, buffer: &[u8], position: &mut usize, at_end: bool) -> Result<Step, Error> {
        let start = *position;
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
        *position = at;
        self.after_value();
        Ok(Step::Token(Token { kind: Kind::Number, start, end: at, flag: integer }))
    }

    fn string(
        &mut self,
        buffer: &[u8],
        position: &mut usize,
        at_end: bool,
        kind: Kind,
    ) -> Result<Step, Error> {
        let quote = *position;
        let start = quote + 1;
        let mut at = start + self.scanned;
        let length = buffer.len();
        loop {
            // Skip eight bytes at a time while none of them needs a closer look.
            while length - at >= 8 {
                let word = load(buffer, at);
                self.non_ascii |= word & HIGHS != 0;
                let stops = stops(word);
                if stops != 0 {
                    at += (stops.trailing_zeros() / 8) as usize;
                    break;
                }
                at += 8;
            }
            if at == length {
                return self.pause(at - start, at_end, length);
            }

            let byte = buffer[at];
            if byte == b'"' {
                break;
            } else if byte == b'\\' {
                self.escaped = true;
                let size = escape(buffer, at, at_end)?;
                if size == 0 {
                    return self.pause(at - start, at_end, length);
                }
                at += size;
            } else if byte < 0x20 {
                return fail(ErrorKind::ControlCharacter, at);
            } else {
                self.non_ascii |= byte >= 0x80;
                at += 1;
            }
        }

        if self.non_ascii && !self.trusted {
            if let Err(error) = std::str::from_utf8(&buffer[start..at]) {
                return fail(ErrorKind::InvalidUtf8, start + error.valid_up_to());
            }
        }
        let token = Token { kind, start, end: at, flag: self.escaped };
        self.scanned = 0;
        self.escaped = false;
        self.non_ascii = false;
        *position = at + 1;
        if kind == Kind::Key {
            self.state = State::Colon;
        } else {
            self.after_value();
        }
        Ok(Step::Token(token))
    }

    fn pause(&mut self, scanned: usize, at_end: bool, length: usize) -> Result<Step, Error> {
        self.scanned = scanned;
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

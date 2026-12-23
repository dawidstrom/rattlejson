use std::io::{self, Write};

use crate::event::Event;
use crate::output::{copy, number, plain, short_float, store, Output, LIMIT, SHORT, SHORT_TEXT};
use crate::stack::Stack;

/// Longer text is escaped in pieces of this size, so that the buffer needs little room.
const PIECE: usize = 1024;

/// Room for what surrounds a value: a comma, two quotes, a colon and a space, or a newline.
/// `Output::copy` also needs 8 bytes to spare.
const AROUND: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// A value, with no comma before it.
    Value,
    /// A key or the object's end, with no comma before the key.
    FirstKey,
    FirstItem,
    KeyOrEnd,
    ItemOrEnd,
    Done,
}

/// Writes one document, a piece at a time.
///
/// It places the commas and colons, and refuses calls that would give malformed JSON with an error
/// of kind `InvalidInput`. The output is compact unless you ask for indentation.
///
/// It gathers its output in a small buffer, so `out` needs none of its own. **What is still there
/// is lost unless you call [`finish`](Writer::finish) or [`flush`](Writer::flush).** A failure of
/// `out` leaves the output incomplete, so don't go on after one.
pub struct Writer<W: Write> {
    out: W,
    buffer: Output,
    next: Next,
    open: Stack,
    /// How many spaces each level adds, or `None` for compact output.
    indent: Option<usize>,
    lines: bool,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Writer<W> {
        Writer {
            out,
            buffer: Output::new(),
            next: Next::Value,
            open: Stack::new(),
            indent: None,
            lines: false,
        }
    }

    /// Puts each item and key on its own line, with `spaces` more for each level.
    pub fn with_indent(mut self, spaces: usize) -> Writer<W> {
        self.indent = Some(spaces);
        self.buffer.not_compact();
        self
    }

    /// Writes any number of documents, each followed by a newline.
    ///
    /// This gives JSON Lines, unless the output is also indented.
    pub fn with_many_documents(mut self) -> Writer<W> {
        self.lines = true;
        self
    }

    pub fn begin_object(&mut self) -> io::Result<()> {
        self.begin(b'{', true, Next::FirstKey)
    }

    pub fn end_object(&mut self) -> io::Result<()> {
        self.end(b'}', Next::FirstKey, Next::KeyOrEnd)
    }

    pub fn begin_array(&mut self) -> io::Result<()> {
        self.begin(b'[', false, Next::FirstItem)
    }

    pub fn end_array(&mut self) -> io::Result<()> {
        self.end(b']', Next::FirstItem, Next::ItemOrEnd)
    }

    // Most keys are literals. Inlined, their length and text become constants in the caller.
    #[inline(always)]
    pub fn key(&mut self, key: &str) -> io::Result<()> {
        let text = key.as_bytes();
        if text.len() <= SHORT_TEXT {
            if let Some(comma) = self.fast_key() {
                let start = self.buffer.len();
                let room = self.buffer.window();
                // A comma that shouldn't be there is overwritten by what follows.
                room[0] = b',';
                room[comma] = b'"';
                if plain(room, comma + 1, text) {
                    let end = comma + 1 + text.len();
                    room[end] = b'"';
                    room[end + 1] = b':';
                    self.next = Next::Value;
                    self.buffer.set_len(start + end + 2);
                    return Ok(());
                }
            }
        }
        self.slow_key(text)
    }

    pub fn string(&mut self, value: &str) -> io::Result<()> {
        let text = value.as_bytes();
        if text.len() <= SHORT_TEXT {
            if let Some(comma) = self.fast_value() {
                let start = self.buffer.len();
                let room = self.buffer.window();
                room[0] = b',';
                room[comma] = b'"';
                if plain(room, comma + 1, text) {
                    let end = comma + 1 + text.len();
                    room[end] = b'"';
                    self.after_value(start + end + 1);
                    return Ok(());
                }
            }
        }
        self.slow_string(text)
    }

    #[inline(never)]
    fn slow_key(&mut self, text: &[u8]) -> io::Result<()> {
        let Some(at) = self.before_key(Output::escaped_room(text.len().min(PIECE))) else {
            return misplaced();
        };
        let at = self.buffer.put(at, b'"');
        let at = if text.len() <= PIECE { self.buffer.escaped(at, text) } else { self.escape_long(at, text)? };
        let at = self.buffer.put(at, b'"');
        self.after_key(at);
        self.spill()
    }

    #[inline(never)]
    fn slow_string(&mut self, text: &[u8]) -> io::Result<()> {
        let Some(at) = self.before_value(Output::escaped_room(text.len().min(PIECE))) else {
            return misplaced();
        };
        let at = self.buffer.put(at, b'"');
        let at = if text.len() <= PIECE { self.buffer.escaped(at, text) } else { self.escape_long(at, text)? };
        let at = self.buffer.put(at, b'"');
        self.after_value(at);
        self.spill()
    }

    pub fn i64(&mut self, value: i64) -> io::Result<()> {
        if let Some(comma) = self.fast_value() {
            let start = self.buffer.len();
            let room = self.buffer.window();
            room[0] = b',';
            room[comma] = b'-';
            let end = number(room, comma + (value < 0) as usize, value.unsigned_abs());
            self.after_value(start + end);
            return Ok(());
        }
        self.slow_number(value < 0, value.unsigned_abs())
    }

    pub fn u64(&mut self, value: u64) -> io::Result<()> {
        if let Some(comma) = self.fast_value() {
            let start = self.buffer.len();
            let room = self.buffer.window();
            room[0] = b',';
            let end = number(room, comma, value);
            self.after_value(start + end);
            return Ok(());
        }
        self.slow_number(false, value)
    }

    #[inline(never)]
    fn slow_number(&mut self, negative: bool, value: u64) -> io::Result<()> {
        let mut text = [0; SHORT];
        text[0] = b'-';
        let end = number(&mut text, negative as usize, value);
        self.raw_value(&text[..end])
    }

    /// Writes a finite number. JSON has no NaN or infinity, so those are refused.
    pub fn f64(&mut self, value: f64) -> io::Result<()> {
        if let Some(comma) = self.fast_value() {
            let start = self.buffer.len();
            let room = self.buffer.window();
            room[0] = b',';
            if let Some(end) = short_float(room, comma, value) {
                self.after_value(start + end);
                return Ok(());
            }
        }
        self.slow_f64(value)
    }

    #[inline(never)]
    fn slow_f64(&mut self, value: f64) -> io::Result<()> {
        if !value.is_finite() {
            return misuse("JSON has no NaN or infinity");
        }
        let mut text = [0; SHORT];
        match short_float(&mut text, 0, value) {
            Some(end) => self.raw_value(&text[..end]),
            // `Debug` keeps the `.0` of a whole number, and gives a large one an exponent.
            None => self.raw_value(format!("{:?}", value).as_bytes()),
        }
    }

    pub fn bool(&mut self, value: bool) -> io::Result<()> {
        // The words are "true" and "false", with the first letter lowest.
        self.word(if value { 0x6575_7274 } else { 0x65_736c_6166 }, 5 - value as usize)
    }

    pub fn null(&mut self) -> io::Result<()> {
        self.word(0x6c6c_756e, 4)
    }

    /// Writes a value of up to eight bytes, the first of which is the lowest.
    #[inline(always)]
    fn word(&mut self, word: u64, length: usize) -> io::Result<()> {
        if let Some(comma) = self.fast_value() {
            let start = self.buffer.len();
            let room = self.buffer.window();
            room[0] = b',';
            store(room, comma, word);
            self.after_value(start + comma + length);
            return Ok(());
        }
        self.raw_value(&word.to_le_bytes()[..length])
    }

    /// Writes an event from a parser. Text and numbers are copied exactly as they were written.
    // An event has room for each kind of text, so inlining this would copy a lot of words around.
    #[inline(never)]
    pub fn event(&mut self, event: &Event<'_>) -> io::Result<()> {
        match event {
            Event::BeginObject => self.begin_object(),
            Event::EndObject => self.end_object(),
            Event::BeginArray => self.begin_array(),
            Event::EndArray => self.end_array(),
            Event::Key(text) => {
                let raw = text.raw();
                if raw.len() <= SHORT_TEXT {
                    if let Some(comma) = self.fast_key() {
                        let start = self.buffer.len();
                        let room = self.buffer.window();
                        room[0] = b',';
                        room[comma] = b'"';
                        let end = copy(room, comma + 1, raw);
                        room[end] = b'"';
                        room[end + 1] = b':';
                        self.next = Next::Value;
                        self.buffer.set_len(start + end + 2);
                        return Ok(());
                    }
                }
                self.slow_raw_key(raw)
            }
            Event::String(text) => {
                let raw = text.raw();
                if raw.len() <= SHORT_TEXT {
                    if let Some(comma) = self.fast_value() {
                        let start = self.buffer.len();
                        let room = self.buffer.window();
                        room[0] = b',';
                        room[comma] = b'"';
                        let end = copy(room, comma + 1, raw);
                        room[end] = b'"';
                        self.after_value(start + end + 1);
                        return Ok(());
                    }
                }
                self.slow_raw_string(raw)
            }
            Event::Number(number) => {
                let raw = number.raw();
                if raw.len() <= SHORT_TEXT {
                    if let Some(comma) = self.fast_value() {
                        let start = self.buffer.len();
                        let room = self.buffer.window();
                        room[0] = b',';
                        let end = copy(room, comma, raw);
                        self.after_value(start + end);
                        return Ok(());
                    }
                }
                self.raw_value(raw)
            }
            Event::Bool(value) => self.bool(*value),
            Event::Null => self.null(),
        }
    }

    #[inline(never)]
    fn slow_raw_key(&mut self, raw: &[u8]) -> io::Result<()> {
        let Some(at) = self.before_key(raw.len().min(LIMIT)) else {
            return misplaced();
        };
        let at = self.buffer.put(at, b'"');
        let at = self.raw(at, raw)?;
        let at = self.buffer.put(at, b'"');
        self.after_key(at);
        self.spill()
    }

    #[inline(never)]
    fn slow_raw_string(&mut self, raw: &[u8]) -> io::Result<()> {
        let Some(at) = self.before_value(raw.len().min(LIMIT)) else {
            return misplaced();
        };
        let at = self.buffer.put(at, b'"');
        let at = self.raw(at, raw)?;
        let at = self.buffer.put(at, b'"');
        self.after_value(at);
        self.spill()
    }

    /// The output, which lacks what has been written since the last flush.
    pub fn get_ref(&self) -> &W {
        &self.out
    }

    /// The output, to empty a `Vec` between messages, for example.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out
    }

    /// Passes on everything written so far, and flushes the output.
    pub fn flush(&mut self) -> io::Result<()> {
        self.empty()?;
        self.out.flush()
    }

    /// Flushes and gives back the output, or fails if a document isn't complete.
    pub fn finish(mut self) -> io::Result<W> {
        let complete = if self.lines { self.next == Next::Value && self.open.depth() == 0 } else { self.next == Next::Done };
        if !complete {
            return misuse("the document isn't complete");
        }
        self.flush()?;
        Ok(self.out)
    }

    // The helpers below give no `io::Result`, since passing one through each of them is slow. Only
    // full buffers and long text can meet an error of `out`.

    fn begin(&mut self, bracket: u8, object: bool, next: Next) -> io::Result<()> {
        if let Some(comma) = self.fast_value() {
            let start = self.buffer.len();
            let room = self.buffer.window();
            room[0] = b',';
            room[comma] = bracket;
            self.buffer.set_len(start + comma + 1);
            self.open.push(object);
            self.next = next;
            return Ok(());
        }
        self.slow_begin(bracket, object, next)
    }

    #[inline(never)]
    fn slow_begin(&mut self, bracket: u8, object: bool, next: Next) -> io::Result<()> {
        let Some(at) = self.before_value(0) else {
            return misplaced();
        };
        let at = self.buffer.put(at, bracket);
        self.buffer.set_len(at);
        self.open.push(object);
        self.next = next;
        self.spill()
    }

    fn end(&mut self, bracket: u8, empty: Next, full: Next) -> io::Result<()> {
        if self.buffer.is_fast() && (self.next == full || self.next == empty) {
            let start = self.buffer.len();
            self.buffer.window()[0] = bracket;
            self.open.pop();
            self.after_value(start + 1);
            return Ok(());
        }
        self.slow_end(bracket, empty, full)
    }

    #[inline(never)]
    fn slow_end(&mut self, bracket: u8, empty: Next, full: Next) -> io::Result<()> {
        self.buffer.reserve(AROUND);
        if self.next != empty && self.next != full {
            return misplaced();
        }
        self.open.pop();
        let mut at = self.buffer.len();
        if self.next == full {
            at = self.new_line(at, 0);
        }
        let at = self.buffer.put(at, bracket);
        self.after_value(at);
        self.spill()
    }

    // They also pass on the place where the output goes on, as `Output` does.

    /// Says whether a comma comes before a value, as 0 or 1, or gives `None` if the fast path can't be
    /// used here.
    #[inline(always)]
    fn fast_value(&self) -> Option<usize> {
        let comma = self.next == Next::ItemOrEnd;
        if self.buffer.is_fast() && (comma || self.next == Next::Value || self.next == Next::FirstItem) {
            return Some(comma as usize);
        }
        None
    }

    /// The same for a key.
    #[inline(always)]
    fn fast_key(&self) -> Option<usize> {
        let comma = self.next == Next::KeyOrEnd;
        if self.buffer.is_fast() && (comma || self.next == Next::FirstKey) {
            return Some(comma as usize);
        }
        None
    }

    /// Writes what comes before a key, and leaves room for what surrounds the key and for `room` more
    /// bytes. Gives `None` if no key can go here.
    #[inline(always)]
    fn before_key(&mut self, room: usize) -> Option<usize> {
        self.buffer.reserve(AROUND + room);
        let mut at = self.buffer.len();
        if self.next == Next::KeyOrEnd {
            at = self.buffer.put(at, b',');
        } else if self.next != Next::FirstKey {
            return None;
        }
        Some(self.new_line(at, room))
    }

    #[inline(always)]
    fn after_key(&mut self, at: usize) {
        self.next = Next::Value;
        let mut at = self.buffer.put(at, b':');
        if self.indent.is_some() {
            at = self.buffer.put(at, b' ');
        }
        self.buffer.set_len(at);
    }

    /// The same for a value.
    #[inline(always)]
    fn before_value(&mut self, room: usize) -> Option<usize> {
        self.buffer.reserve(AROUND + room);
        let mut at = self.buffer.len();
        if self.next == Next::Value {
            return Some(at);
        }
        if self.next == Next::ItemOrEnd {
            at = self.buffer.put(at, b',');
        } else if self.next != Next::FirstItem {
            return None;
        }
        Some(self.new_line(at, room))
    }

    #[inline(always)]
    fn after_value(&mut self, at: usize) {
        let mut at = at;
        self.next = if self.open.in_object() {
            Next::KeyOrEnd
        } else if self.open.depth() > 0 {
            Next::ItemOrEnd
        } else if self.lines {
            at = self.buffer.put(at, b'\n');
            Next::Value
        } else {
            Next::Done
        };
        self.buffer.set_len(at);
    }

    /// Starts an indented line, unless the output is compact.
    #[inline(always)]
    fn new_line(&mut self, at: usize, room: usize) -> usize {
        match self.indent {
            Some(spaces) => self.indented_line(at, spaces, room),
            None => at,
        }
    }

    #[inline(never)]
    fn indented_line(&mut self, at: usize, spaces: usize, room: usize) -> usize {
        let at = self.buffer.put(at, b'\n');
        self.buffer.set_len(at);
        for _ in 0..self.open.depth() {
            for _ in 0..spaces {
                self.buffer.reserve(1);
                let at = self.buffer.put(self.buffer.len(), b' ');
                self.buffer.set_len(at);
            }
        }
        // The indentation may have used up the room for what follows.
        self.buffer.reserve(AROUND + room);
        self.buffer.len()
    }

    /// Writes a number or a word as it is.
    #[inline(never)]
    fn raw_value(&mut self, value: &[u8]) -> io::Result<()> {
        let Some(at) = self.before_value(value.len().min(LIMIT)) else {
            return misplaced();
        };
        let at = self.raw(at, value)?;
        self.after_value(at);
        self.spill()
    }

    /// Copies bytes. Long ones go straight to the output.
    #[inline(always)]
    fn raw(&mut self, at: usize, raw: &[u8]) -> io::Result<usize> {
        if raw.len() > LIMIT {
            return self.raw_long(at, raw);
        }
        Ok(self.buffer.copy(at, raw))
    }

    #[cold]
    #[inline(never)]
    fn raw_long(&mut self, at: usize, raw: &[u8]) -> io::Result<usize> {
        self.buffer.set_len(at);
        self.empty()?;
        self.out.write_all(raw)?;
        Ok(0)
    }

    #[inline(never)]
    fn escape_long(&mut self, at: usize, text: &[u8]) -> io::Result<usize> {
        self.buffer.set_len(at);
        for piece in text.chunks(PIECE) {
            self.buffer.reserve(AROUND + Output::escaped_room(piece.len()));
            let at = self.buffer.escaped(self.buffer.len(), piece);
            self.buffer.set_len(at);
            self.spill()?;
        }
        // Room for what follows the text.
        self.buffer.reserve(AROUND);
        Ok(self.buffer.len())
    }

    /// Passes the buffer on once it is full.
    #[inline(always)]
    fn spill(&mut self) -> io::Result<()> {
        if self.buffer.len() >= LIMIT {
            return self.empty();
        }
        Ok(())
    }

    #[inline(never)]
    fn empty(&mut self) -> io::Result<()> {
        self.out.write_all(self.buffer.as_slice())?;
        self.buffer.set_len(0);
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn misplaced() -> io::Result<()> {
    misuse("this can't go here")
}

fn misuse<T>(message: &str) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidInput, message))
}

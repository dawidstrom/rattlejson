use std::io::{self, Write};

use crate::event::Event;
use crate::output::{Output, NUMBER};
use crate::stack::Stack;

/// How much output is gathered before it is passed on.
const LIMIT: usize = 16 * 1024;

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

    pub fn key(&mut self, key: &str) -> io::Result<()> {
        let text = key.as_bytes();
        if !self.before_key(Output::escaped_room(text.len().min(PIECE))) {
            return misplaced();
        }
        self.buffer.put(b'"');
        if text.len() <= PIECE {
            self.buffer.escaped(text);
        } else {
            self.escape_long(text)?;
        }
        self.buffer.put(b'"');
        self.after_key();
        self.spill()
    }

    pub fn string(&mut self, value: &str) -> io::Result<()> {
        let text = value.as_bytes();
        if !self.before_value(Output::escaped_room(text.len().min(PIECE))) {
            return misplaced();
        }
        self.buffer.put(b'"');
        if text.len() <= PIECE {
            self.buffer.escaped(text);
        } else {
            self.escape_long(text)?;
        }
        self.buffer.put(b'"');
        self.after_value();
        self.spill()
    }

    pub fn i64(&mut self, value: i64) -> io::Result<()> {
        if !self.before_value(NUMBER) {
            return misplaced();
        }
        if value < 0 {
            self.buffer.put(b'-');
        }
        self.buffer.number(value.unsigned_abs());
        self.after_value();
        self.spill()
    }

    pub fn u64(&mut self, value: u64) -> io::Result<()> {
        if !self.before_value(NUMBER) {
            return misplaced();
        }
        self.buffer.number(value);
        self.after_value();
        self.spill()
    }

    /// Writes a finite number. JSON has no NaN or infinity, so those are refused.
    pub fn f64(&mut self, value: f64) -> io::Result<()> {
        if !value.is_finite() {
            return misuse("JSON has no NaN or infinity");
        }
        if !self.before_value(NUMBER) {
            return misplaced();
        }
        if !self.buffer.short_float(value) {
            // `Debug` keeps the `.0` of a whole number, and gives a large one an exponent.
            self.buffer.copy(format!("{:?}", value).as_bytes());
        }
        self.after_value();
        self.spill()
    }

    pub fn bool(&mut self, value: bool) -> io::Result<()> {
        self.raw_value(if value { b"true".as_slice() } else { b"false".as_slice() })
    }

    pub fn null(&mut self) -> io::Result<()> {
        self.raw_value(b"null")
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
                if !self.before_key(raw.len().min(LIMIT)) {
                    return misplaced();
                }
                self.buffer.put(b'"');
                self.raw(raw)?;
                self.buffer.put(b'"');
                self.after_key();
                self.spill()
            }
            Event::String(text) => {
                let raw = text.raw();
                if !self.before_value(raw.len().min(LIMIT)) {
                    return misplaced();
                }
                self.buffer.put(b'"');
                self.raw(raw)?;
                self.buffer.put(b'"');
                self.after_value();
                self.spill()
            }
            Event::Number(number) => self.raw_value(number.raw()),
            Event::Bool(value) => self.bool(*value),
            Event::Null => self.null(),
        }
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
        if !self.before_value(0) {
            return misplaced();
        }
        self.buffer.put(bracket);
        self.open.push(object);
        self.next = next;
        self.spill()
    }

    fn end(&mut self, bracket: u8, empty: Next, full: Next) -> io::Result<()> {
        self.buffer.reserve(AROUND);
        if self.next != empty && self.next != full {
            return misplaced();
        }
        self.open.pop();
        if self.next == full {
            self.new_line(0);
        }
        self.buffer.put(bracket);
        self.after_value();
        self.spill()
    }

    /// Whether a key can go here. If so, it writes what comes before it, and leaves room for what
    /// surrounds the key and for `room` more bytes.
    #[inline(always)]
    fn before_key(&mut self, room: usize) -> bool {
        self.buffer.reserve(AROUND + room);
        if self.next == Next::KeyOrEnd {
            self.buffer.put(b',');
        } else if self.next != Next::FirstKey {
            return false;
        }
        self.new_line(room);
        true
    }

    #[inline(always)]
    fn after_key(&mut self) {
        self.next = Next::Value;
        self.buffer.put(b':');
        if self.indent.is_some() {
            self.buffer.put(b' ');
        }
    }

    /// The same for a value.
    #[inline(always)]
    fn before_value(&mut self, room: usize) -> bool {
        self.buffer.reserve(AROUND + room);
        if self.next == Next::Value {
            return true;
        }
        if self.next == Next::ItemOrEnd {
            self.buffer.put(b',');
        } else if self.next != Next::FirstItem {
            return false;
        }
        self.new_line(room);
        true
    }

    #[inline(always)]
    fn after_value(&mut self) {
        self.next = if self.open.in_object() {
            Next::KeyOrEnd
        } else if self.open.depth() > 0 {
            Next::ItemOrEnd
        } else if self.lines {
            self.buffer.put(b'\n');
            Next::Value
        } else {
            Next::Done
        };
    }

    /// Starts an indented line, unless the output is compact.
    #[inline(always)]
    fn new_line(&mut self, room: usize) {
        if let Some(spaces) = self.indent {
            self.indented_line(spaces, room);
        }
    }

    #[inline(never)]
    fn indented_line(&mut self, spaces: usize, room: usize) {
        self.buffer.put(b'\n');
        for _ in 0..self.open.depth() {
            for _ in 0..spaces {
                self.buffer.reserve(1);
                self.buffer.put(b' ');
            }
        }
        // The indentation may have used up the room for what follows.
        self.buffer.reserve(AROUND + room);
    }

    /// Writes a number or a word as it is.
    fn raw_value(&mut self, value: &[u8]) -> io::Result<()> {
        if !self.before_value(value.len().min(LIMIT)) {
            return misplaced();
        }
        self.raw(value)?;
        self.after_value();
        self.spill()
    }

    /// Copies bytes. Long ones go straight to the output.
    #[inline(always)]
    fn raw(&mut self, raw: &[u8]) -> io::Result<()> {
        if raw.len() > LIMIT {
            return self.raw_long(raw);
        }
        self.buffer.copy(raw);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn raw_long(&mut self, raw: &[u8]) -> io::Result<()> {
        self.empty()?;
        self.out.write_all(raw)
    }

    #[inline(never)]
    fn escape_long(&mut self, text: &[u8]) -> io::Result<()> {
        for piece in text.chunks(PIECE) {
            self.buffer.reserve(AROUND + Output::escaped_room(piece.len()));
            self.buffer.escaped(piece);
            self.spill()?;
        }
        Ok(())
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
        self.buffer.clear();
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

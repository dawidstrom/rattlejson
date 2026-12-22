use std::io::{self, Write};

use crate::event::Event;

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

/// Writes one compact document, a piece at a time.
///
/// It places the commas and colons, and refuses calls that would give malformed JSON with an error
/// of kind `InvalidInput`. It makes many small writes, so give it a `Vec` or a `BufWriter`.
pub struct Writer<W: Write> {
    out: W,
    next: Next,
    /// Whether each open container is an object.
    open: Vec<bool>,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Writer<W> {
        Writer { out, next: Next::Value, open: Vec::new() }
    }

    pub fn begin_object(&mut self) -> io::Result<()> {
        self.before_value()?;
        self.open.push(true);
        self.next = Next::FirstKey;
        self.out.write_all(b"{")
    }

    pub fn end_object(&mut self) -> io::Result<()> {
        if self.next != Next::FirstKey && self.next != Next::KeyOrEnd {
            return misuse("no object can end here");
        }
        self.end(b"}")
    }

    pub fn begin_array(&mut self) -> io::Result<()> {
        self.before_value()?;
        self.open.push(false);
        self.next = Next::FirstItem;
        self.out.write_all(b"[")
    }

    pub fn end_array(&mut self) -> io::Result<()> {
        if self.next != Next::FirstItem && self.next != Next::ItemOrEnd {
            return misuse("no array can end here");
        }
        self.end(b"]")
    }

    pub fn key(&mut self, key: &str) -> io::Result<()> {
        self.before_key()?;
        self.quoted(key)?;
        self.after_key()
    }

    pub fn string(&mut self, value: &str) -> io::Result<()> {
        self.before_value()?;
        self.quoted(value)?;
        self.after_value()
    }

    pub fn i64(&mut self, value: i64) -> io::Result<()> {
        self.before_value()?;
        write!(self.out, "{}", value)?;
        self.after_value()
    }

    pub fn u64(&mut self, value: u64) -> io::Result<()> {
        self.before_value()?;
        write!(self.out, "{}", value)?;
        self.after_value()
    }

    /// Writes a finite number. JSON has no NaN or infinity, so those are refused.
    pub fn f64(&mut self, value: f64) -> io::Result<()> {
        if !value.is_finite() {
            return misuse("JSON has no NaN or infinity");
        }
        self.before_value()?;
        // `Debug` keeps the `.0` of a whole number, and gives a large one an exponent.
        write!(self.out, "{:?}", value)?;
        self.after_value()
    }

    pub fn bool(&mut self, value: bool) -> io::Result<()> {
        self.raw_value(if value { b"true".as_slice() } else { b"false".as_slice() })
    }

    pub fn null(&mut self) -> io::Result<()> {
        self.raw_value(b"null")
    }

    /// Writes an event from a parser. Text and numbers are copied exactly as they were written.
    pub fn event(&mut self, event: &Event<'_>) -> io::Result<()> {
        match event {
            Event::BeginObject => self.begin_object(),
            Event::EndObject => self.end_object(),
            Event::BeginArray => self.begin_array(),
            Event::EndArray => self.end_array(),
            Event::Key(text) => {
                self.before_key()?;
                self.raw_quoted(text.raw())?;
                self.after_key()
            }
            Event::String(text) => {
                self.before_value()?;
                self.raw_quoted(text.raw())?;
                self.after_value()
            }
            Event::Number(number) => self.raw_value(number.as_str().as_bytes()),
            Event::Bool(value) => self.bool(*value),
            Event::Null => self.null(),
        }
    }

    /// Flushes and gives back the output, or fails if the document isn't complete.
    pub fn finish(mut self) -> io::Result<W> {
        if self.next != Next::Done {
            return misuse("the document isn't complete");
        }
        self.out.flush()?;
        Ok(self.out)
    }

    fn before_key(&mut self) -> io::Result<()> {
        match self.next {
            Next::FirstKey => Ok(()),
            Next::KeyOrEnd => self.out.write_all(b","),
            _ => misuse("no key can go here"),
        }
    }

    fn after_key(&mut self) -> io::Result<()> {
        self.next = Next::Value;
        self.out.write_all(b":")
    }

    fn before_value(&mut self) -> io::Result<()> {
        match self.next {
            Next::Value | Next::FirstItem => Ok(()),
            Next::ItemOrEnd => self.out.write_all(b","),
            _ => misuse("no value can go here"),
        }
    }

    fn after_value(&mut self) -> io::Result<()> {
        self.next = match self.open.last() {
            None => Next::Done,
            Some(true) => Next::KeyOrEnd,
            Some(false) => Next::ItemOrEnd,
        };
        Ok(())
    }

    fn end(&mut self, bracket: &[u8]) -> io::Result<()> {
        self.open.pop();
        self.out.write_all(bracket)?;
        self.after_value()
    }

    fn raw_value(&mut self, value: &[u8]) -> io::Result<()> {
        self.before_value()?;
        self.out.write_all(value)?;
        self.after_value()
    }

    fn raw_quoted(&mut self, raw: &[u8]) -> io::Result<()> {
        self.out.write_all(b"\"")?;
        self.out.write_all(raw)?;
        self.out.write_all(b"\"")
    }

    fn quoted(&mut self, value: &str) -> io::Result<()> {
        let bytes = value.as_bytes();
        self.out.write_all(b"\"")?;
        let mut plain = 0;
        let mut i = 0;
        while i < bytes.len() {
            let byte = bytes[i];
            if byte >= 0x20 && byte != b'"' && byte != b'\\' {
                i += 1;
                continue;
            }
            self.out.write_all(&bytes[plain..i])?;
            match byte {
                b'"' => self.out.write_all(b"\\\"")?,
                b'\\' => self.out.write_all(b"\\\\")?,
                b'\n' => self.out.write_all(b"\\n")?,
                b'\r' => self.out.write_all(b"\\r")?,
                b'\t' => self.out.write_all(b"\\t")?,
                _ => {
                    let digits = b"0123456789abcdef";
                    let high = digits[(byte >> 4) as usize];
                    let low = digits[(byte & 15) as usize];
                    self.out.write_all(&[b'\\', b'u', b'0', b'0', high, low])?;
                }
            }
            i += 1;
            plain = i;
        }
        self.out.write_all(&bytes[plain..])?;
        self.out.write_all(b"\"")
    }
}

fn misuse<T>(message: &str) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidInput, message))
}

use std::io::{ErrorKind as IoErrorKind, Read};

use crate::error::{Error, ErrorKind, StreamError};
use crate::event::{to_event, Event};
use crate::machine::{Machine, Step, Token};

const DEFAULT_CAPACITY: usize = 64 * 1024;

/// Walks a document as it arrives from a reader.
///
/// It holds one buffer, which grows only if a single token doesn't fit. Each event borrows from
/// that buffer, so it has to be used before the next one is asked for.
pub struct StreamParser<R: Read> {
    reader: R,
    buffer: Vec<u8>,
    /// The next byte to parse, and the end of what has been read.
    position: usize,
    filled: usize,
    /// How many bytes were dropped from the buffer's front.
    dropped: usize,
    max_buffer: usize,
    at_end: bool,
    machine: Machine,
    finished: bool,
}

impl<R: Read> StreamParser<R> {
    pub fn new(reader: R) -> StreamParser<R> {
        StreamParser::with_capacity(DEFAULT_CAPACITY, reader)
    }

    /// Starts with a buffer of `capacity` bytes.
    pub fn with_capacity(capacity: usize, reader: R) -> StreamParser<R> {
        StreamParser {
            reader,
            buffer: vec![0; capacity.max(1)],
            position: 0,
            filled: 0,
            dropped: 0,
            max_buffer: usize::MAX,
            at_end: false,
            machine: Machine::new(false),
            finished: false,
        }
    }

    /// Refuses input with more than `limit` open containers. There is no limit by default.
    pub fn with_max_depth(mut self, limit: usize) -> StreamParser<R> {
        self.machine.set_max_depth(limit);
        self
    }

    /// Refuses a token for which the buffer would have to grow past `limit` bytes. There is no limit
    /// by default.
    ///
    /// Set one for input that you don't trust, since an endless string would use up the memory.
    pub fn with_max_buffer(mut self, limit: usize) -> StreamParser<R> {
        self.max_buffer = limit;
        self
    }

    /// Allows any number of documents, one after another, as in JSON Lines. The default is exactly one.
    ///
    /// Whitespace may separate them, but doesn't have to. An event that leaves `depth()` at 0 ends
    /// its document.
    pub fn with_many_documents(mut self) -> StreamParser<R> {
        self.machine.allow_many();
        self
    }

    /// How many containers are open.
    pub fn depth(&self) -> usize {
        self.machine.depth()
    }

    /// How many bytes have been consumed. This may include a comma or colon after the last event.
    pub fn offset(&self) -> usize {
        self.dropped + self.position
    }

    /// The next event, or `None` after the end of the document or an error.
    ///
    /// It reads only when the buffer has no whole token left. If the reader fails, nothing is lost,
    /// and you can ask again. So a non-blocking socket works: on `WouldBlock`, wait and retry.
    pub fn next_event(&mut self) -> Result<Option<Event<'_>>, StreamError> {
        match self.advance()? {
            Some(token) => Ok(Some(to_event(&self.buffer, token))),
            None => Ok(None),
        }
    }

    /// Skips the next event and, if it opens a container, everything in that.
    ///
    /// After a key, this skips the key's value.
    pub fn skip_value(&mut self) -> Result<(), StreamError> {
        let depth = self.depth();
        self.advance()?;
        if self.depth() > depth {
            self.skip_container()?;
        }
        Ok(())
    }

    /// Skips the rest of the innermost open container, including its end.
    pub fn skip_container(&mut self) -> Result<(), StreamError> {
        let depth = self.depth();
        while depth > 0 && self.depth() >= depth {
            if self.advance()?.is_none() {
                break;
            }
        }
        Ok(())
    }

    fn advance(&mut self) -> Result<Option<Token>, StreamError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            let ready = &self.buffer[..self.filled];
            match self.machine.step(ready, &mut self.position, self.at_end) {
                Ok(Step::Token(token)) => return Ok(Some(token)),
                Ok(Step::End) => {
                    self.finished = true;
                    return Ok(None);
                }
                Ok(Step::NeedMore) => self.fill()?,
                Err(error) => {
                    self.finished = true;
                    let offset = self.dropped + error.offset;
                    return Err(StreamError::Syntax(Error { kind: error.kind, offset }));
                }
            }
        }
    }

    fn fill(&mut self) -> Result<(), StreamError> {
        if self.position > 0 {
            self.buffer.copy_within(self.position..self.filled, 0);
            self.dropped += self.position;
            self.filled -= self.position;
            self.position = 0;
        }
        if self.filled == self.buffer.len() {
            if self.filled >= self.max_buffer {
                self.finished = true;
                return Err(StreamError::Syntax(Error { kind: ErrorKind::TooLong, offset: self.dropped }));
            }
            let doubled = self.buffer.len() * 2;
            self.buffer.resize(doubled.min(self.max_buffer), 0);
        }
        loop {
            match self.reader.read(&mut self.buffer[self.filled..]) {
                Ok(count) => {
                    self.filled += count;
                    self.at_end = count == 0;
                    return Ok(());
                }
                Err(error) if error.kind() == IoErrorKind::Interrupted => {}
                Err(error) => return Err(StreamError::Io(error)),
            }
        }
    }
}

use std::io::{ErrorKind as IoErrorKind, Read};

use crate::error::{Error, ErrorKind, StreamError};
use crate::event::{to_event, Event};
use crate::machine::{Kind, Machine, Placed, Step, BATCH, MARGIN};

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
    /// Tokens found ahead of time, the next one to give, and how many there are. The buffer stays as
    /// it is until the last one is taken.
    tokens: Box<[Placed; BATCH]>,
    next: usize,
    count: usize,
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
            tokens: Box::new([Placed::NONE; BATCH]),
            next: 0,
            count: 0,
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
        if self.next > 0 {
            self.tokens[self.next - 1].depth
        } else {
            self.machine.depth()
        }
    }

    /// How many bytes have been consumed. This may include whitespace, a comma or a colon after the
    /// last event.
    pub fn offset(&self) -> usize {
        if self.next > 0 {
            let last = self.tokens[self.next - 1].token;
            self.dropped + last.end + (last.kind == Kind::Key || last.kind == Kind::String) as usize
        } else {
            self.dropped + self.position
        }
    }

    /// The next event, or `None` after the end of the document or an error.
    ///
    /// It reads only when the buffer has no whole token left. If the reader fails, nothing is lost,
    /// and you can ask again. So a non-blocking socket works: on `WouldBlock`, wait and retry.
    pub fn next_event(&mut self) -> Result<Option<Event<'_>>, StreamError> {
        if self.next == self.count && !self.refill()? {
            return Ok(None);
        }
        let token = self.tokens[self.next].token;
        self.next += 1;
        Ok(Some(to_event(&self.buffer, token)))
    }

    /// Skips the next event and, if it opens a container, everything in that.
    ///
    /// After a key, this skips the key's value.
    pub fn skip_value(&mut self) -> Result<(), StreamError> {
        let depth = self.depth();
        self.next_event()?;
        if self.depth() > depth {
            self.skip_container()?;
        }
        Ok(())
    }

    /// Skips the rest of the innermost open container, including its end.
    pub fn skip_container(&mut self) -> Result<(), StreamError> {
        let depth = self.depth();
        while depth > 0 && self.depth() >= depth {
            if self.next_event()?.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// Finds the next tokens, and says whether there are any.
    #[inline(never)]
    fn refill(&mut self) -> Result<bool, StreamError> {
        self.next = 0;
        self.count = 0;
        if self.finished {
            return Ok(false);
        }
        loop {
            let ready = &self.buffer[..self.filled];
            let mut count = self.machine.batch(ready, &mut self.position, self.at_end, &mut self.tokens);
            // `batch` stops short of the buffer's end, which is where most messages end too.
            while count > 0 && count < BATCH && ready.len() - self.position < MARGIN {
                // Anything but a token comes up again when these are used up.
                let Ok(Step::Token(token)) = self.machine.step(ready, &mut self.position, self.at_end) else {
                    break;
                };
                self.tokens[count] = Placed { token, depth: self.machine.depth() };
                count += 1;
            }
            if count > 0 {
                self.count = count;
                return Ok(true);
            }
            match self.machine.step(ready, &mut self.position, self.at_end) {
                Ok(Step::Token(token)) => {
                    self.tokens[0] = Placed { token, depth: self.machine.depth() };
                    self.count = 1;
                    return Ok(true);
                }
                Ok(Step::End) => {
                    self.finished = true;
                    return Ok(false);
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

use crate::error::{Error, ErrorKind};
use crate::event::{to_event, Event};
use crate::machine::{Machine, Step};

/// Walks documents whose bytes you hand over as they arrive, for async code and event loops.
///
/// [`push`](PushParser::push) some bytes, then take events until there are none, and repeat. A token
/// may be cut anywhere between two pushes.
pub struct PushParser {
    buffer: Vec<u8>,
    position: usize,
    /// How many bytes were dropped from the buffer's front.
    dropped: usize,
    max_buffer: usize,
    at_end: bool,
    machine: Machine,
    finished: bool,
}

impl Default for PushParser {
    fn default() -> PushParser {
        PushParser::new()
    }
}

impl PushParser {
    pub fn new() -> PushParser {
        PushParser {
            buffer: Vec::new(),
            position: 0,
            dropped: 0,
            max_buffer: usize::MAX,
            at_end: false,
            machine: Machine::new(false),
            finished: false,
        }
    }

    /// Refuses input with more than `limit` open containers. There is no limit by default.
    pub fn with_max_depth(mut self, limit: usize) -> PushParser {
        self.machine.set_max_depth(limit);
        self
    }

    /// Refuses a token that is still unfinished after `limit` bytes. There is no limit by default.
    ///
    /// Set one for input that you don't trust, since an endless string would use up the memory.
    pub fn with_max_buffer(mut self, limit: usize) -> PushParser {
        self.max_buffer = limit;
        self
    }

    /// Allows any number of documents, one after another, as in JSON Lines. The default is exactly one.
    ///
    /// Whitespace may separate them, but doesn't have to. An event that leaves `depth()` at 0 ends
    /// its document.
    pub fn with_many_documents(mut self) -> PushParser {
        self.machine.allow_many();
        self
    }

    /// Adds bytes to the end of the input.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.position > 0 {
            let left = self.buffer.len() - self.position;
            self.buffer.copy_within(self.position.., 0);
            self.buffer.truncate(left);
            self.dropped += self.position;
            self.position = 0;
        }
        self.buffer.extend_from_slice(bytes);
    }

    /// Says that no more bytes will come, so that an unfinished document is an error.
    pub fn end(&mut self) {
        self.at_end = true;
    }

    /// Whether [`end`](PushParser::end) was called.
    pub fn is_ended(&self) -> bool {
        self.at_end
    }

    /// How many containers are open.
    pub fn depth(&self) -> usize {
        self.machine.depth()
    }

    /// How many bytes have been consumed. This may include a comma or colon after the last event.
    pub fn offset(&self) -> usize {
        self.dropped + self.position
    }

    /// The next event, or `None` if no whole token is left.
    ///
    /// After [`end`](PushParser::end), `None` means that the input was complete. After an error, it
    /// is always `None`.
    pub fn next_event(&mut self) -> Result<Option<Event<'_>>, Error> {
        if self.finished {
            return Ok(None);
        }
        match self.machine.step(&self.buffer, &mut self.position, self.at_end) {
            Ok(Step::Token(token)) => Ok(Some(to_event(&self.buffer, token))),
            Ok(_) => {
                if self.buffer.len() - self.position > self.max_buffer {
                    self.finished = true;
                    return Err(Error { kind: ErrorKind::TooLong, offset: self.offset() });
                }
                Ok(None)
            }
            Err(error) => {
                self.finished = true;
                Err(Error { kind: error.kind, offset: self.dropped + error.offset })
            }
        }
    }
}

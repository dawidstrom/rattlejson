use crate::error::Error;
use crate::event::{to_event, Event};
use crate::machine::{Machine, Step};

/// Walks a document that is already in memory. Its events borrow from the input.
///
/// It is also an `Iterator`, which ends after the document or after the first error.
pub struct Parser<'a> {
    input: &'a [u8],
    position: usize,
    machine: Machine,
    finished: bool,
}

impl<'a> Parser<'a> {
    /// Parses bytes, checking that each string is UTF-8.
    pub fn new(input: &'a [u8]) -> Parser<'a> {
        Parser { input, position: 0, machine: Machine::new(false), finished: false }
    }

    /// Parses text, which needs no UTF-8 check.
    pub fn from_text(input: &'a str) -> Parser<'a> {
        Parser { input: input.as_bytes(), position: 0, machine: Machine::new(true), finished: false }
    }

    /// Refuses input with more than `limit` open containers. There is no limit by default.
    pub fn with_max_depth(mut self, limit: usize) -> Parser<'a> {
        self.machine.set_max_depth(limit);
        self
    }

    /// Allows any number of documents, one after another, as in JSON Lines. The default is exactly one.
    ///
    /// Whitespace may separate them, but doesn't have to. An event that leaves `depth()` at 0 ends
    /// its document.
    pub fn with_many_documents(mut self) -> Parser<'a> {
        self.machine.allow_many();
        self
    }

    /// How many containers are open.
    pub fn depth(&self) -> usize {
        self.machine.depth()
    }

    /// How many bytes have been consumed. This may include a comma or colon after the last event.
    pub fn offset(&self) -> usize {
        self.position
    }

    /// The next event, or `None` after the end of the document or an error.
    pub fn next_event(&mut self) -> Result<Option<Event<'a>>, Error> {
        if self.finished {
            return Ok(None);
        }
        match self.machine.step(self.input, &mut self.position, true) {
            Ok(Step::Token(token)) => Ok(Some(to_event(self.input, token))),
            Ok(_) => {
                self.finished = true;
                Ok(None)
            }
            Err(error) => {
                self.finished = true;
                Err(error)
            }
        }
    }

    /// Skips the next event and, if it opens a container, everything in that.
    ///
    /// After a key, this skips the key's value.
    pub fn skip_value(&mut self) -> Result<(), Error> {
        let depth = self.depth();
        self.next_event()?;
        if self.depth() > depth {
            self.skip_container()?;
        }
        Ok(())
    }

    /// Skips the rest of the innermost open container, including its end.
    pub fn skip_container(&mut self) -> Result<(), Error> {
        let depth = self.depth();
        while depth > 0 && self.depth() >= depth {
            if self.next_event()?.is_none() {
                break;
            }
        }
        Ok(())
    }
}

impl<'a> Iterator for Parser<'a> {
    type Item = Result<Event<'a>, Error>;

    fn next(&mut self) -> Option<Result<Event<'a>, Error>> {
        match self.next_event() {
            Ok(Some(event)) => Some(Ok(event)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        }
    }
}

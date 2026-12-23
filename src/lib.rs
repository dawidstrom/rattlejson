//! A fast, iterative JSON library.
//!
//! * [`Parser`] walks JSON that is already in memory, without copying it.
//! * [`StreamParser`] walks JSON as it arrives from any `Read`.
//! * [`PushParser`] walks JSON that you hand over in pieces, for async code and event loops.
//! * [`Writer`] produces JSON one event at a time.
//!
//! Nothing here recurses, so deeply nested input can't overflow the stack.

#![forbid(unsafe_code)]

mod error;
mod event;
mod machine;
mod output;
mod parser;
mod push;
mod stack;
mod stream;
mod vector;
mod writer;

#[cfg(test)]
mod tests;

pub use error::{Error, ErrorKind, StreamError};
pub use event::{Event, Number, Text};
pub use parser::Parser;
pub use push::PushParser;
pub use stream::StreamParser;
pub use writer::Writer;

/// The version of this library.
pub const VERSION: &str = "0.1.1";

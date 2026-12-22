use std::fmt;
use std::io;

/// What is wrong with the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The input ended in the middle of a document.
    UnexpectedEnd,
    /// A byte that can't appear here.
    UnexpectedByte,
    /// Something other than whitespace follows the document.
    TrailingData,
    /// A number that breaks JSON's grammar, such as `01` or `1.`.
    InvalidNumber,
    /// An unknown escape, or half of a surrogate pair.
    InvalidEscape,
    /// An unescaped control character in a string.
    ControlCharacter,
    /// A string that isn't valid UTF-8.
    InvalidUtf8,
    /// More open containers than the parser's limit.
    TooDeep,
    /// A token that doesn't fit in the parser's limit on its buffer.
    TooLong,
}

/// A syntax error, and the byte offset at which it was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub offset: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self.kind {
            ErrorKind::UnexpectedEnd => "unexpected end of input",
            ErrorKind::UnexpectedByte => "unexpected byte",
            ErrorKind::TrailingData => "trailing data after the document",
            ErrorKind::InvalidNumber => "invalid number",
            ErrorKind::InvalidEscape => "invalid escape",
            ErrorKind::ControlCharacter => "unescaped control character",
            ErrorKind::InvalidUtf8 => "invalid UTF-8",
            ErrorKind::TooDeep => "nested too deeply",
            ErrorKind::TooLong => "token too long",
        };
        write!(f, "{} at byte {}", text, self.offset)
    }
}

impl std::error::Error for Error {}

/// Why a [`StreamParser`](crate::StreamParser) stopped.
#[derive(Debug)]
pub enum StreamError {
    /// The reader failed.
    Io(io::Error),
    /// The JSON is malformed.
    Syntax(Error),
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamError::Io(error) => write!(f, "read failed: {}", error),
            StreamError::Syntax(error) => write!(f, "{}", error),
        }
    }
}

impl std::error::Error for StreamError {}

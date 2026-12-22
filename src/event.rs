use crate::machine::{hex4, Kind, Token};

/// One step of a walk through a document.
#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    BeginObject,
    EndObject,
    BeginArray,
    EndArray,
    /// An object's key. Its value is the next event.
    Key(Text<'a>),
    String(Text<'a>),
    Number(Number<'a>),
    Bool(bool),
    Null,
}

/// A string as it appears in the input, between its quotes.
///
/// Its escapes and UTF-8 have been checked, but nothing is decoded until you ask.
#[derive(Clone, Copy, Debug)]
pub struct Text<'a> {
    raw: &'a [u8],
    escaped: bool,
}

impl<'a> Text<'a> {
    /// The bytes between the quotes, with any escapes still in place.
    pub fn raw(&self) -> &'a [u8] {
        self.raw
    }

    /// The text, borrowed from the input, or `None` if it has escapes to decode.
    pub fn as_str(&self) -> Option<&'a str> {
        if self.escaped {
            None
        } else {
            Some(text(self.raw))
        }
    }

    /// Whether the decoded text is `other`.
    pub fn equals(&self, other: &str) -> bool {
        if self.escaped {
            self.decode() == other
        } else {
            self.raw == other.as_bytes()
        }
    }

    /// The decoded text.
    pub fn decode(&self) -> String {
        let mut out = String::with_capacity(self.raw.len());
        self.decode_into(&mut out);
        out
    }

    /// Appends the decoded text to `out`, so that one buffer can serve many strings.
    pub fn decode_into(&self, out: &mut String) {
        let raw = self.raw;
        if !self.escaped {
            out.push_str(text(raw));
            return;
        }
        let mut plain = 0;
        let mut i = 0;
        while i < raw.len() {
            if raw[i] != b'\\' {
                i += 1;
                continue;
            }
            out.push_str(text(&raw[plain..i]));
            let decoded = match raw[i + 1] {
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => {
                    let mut code = hex4(raw, i + 2).unwrap_or(0xFFFD);
                    i += 4;
                    if code >= 0xD800 && code < 0xDC00 {
                        // The scanner has checked that the other half follows.
                        let low = hex4(raw, i + 4).unwrap_or(0xDC00);
                        code = 0x10000 + (code - 0xD800) * 0x400 + (low - 0xDC00);
                        i += 6;
                    }
                    char::from_u32(code).unwrap_or('\u{FFFD}')
                }
                other => other as char,
            };
            out.push(decoded);
            i += 2;
            plain = i;
        }
        out.push_str(text(&raw[plain..]));
    }
}

/// A number as it appears in the input. It is converted only when you ask.
#[derive(Clone, Copy, Debug)]
pub struct Number<'a> {
    raw: &'a [u8],
    integer: bool,
}

impl<'a> Number<'a> {
    /// The number's digits, exactly as written.
    pub fn as_str(&self) -> &'a str {
        text(self.raw)
    }

    /// Whether it is written with no fraction or exponent.
    pub fn is_integer(&self) -> bool {
        self.integer
    }

    /// Its value, if it is written as an integer and fits.
    pub fn as_i64(&self) -> Option<i64> {
        if self.integer {
            self.as_str().parse::<i64>().ok()
        } else {
            None
        }
    }

    /// Its value, if it is written as an integer and fits.
    pub fn as_u64(&self) -> Option<u64> {
        if self.integer {
            self.as_str().parse::<u64>().ok()
        } else {
            None
        }
    }

    /// The nearest `f64`. A number that is too large gives an infinity.
    pub fn as_f64(&self) -> f64 {
        self.as_str().parse::<f64>().unwrap_or(f64::NAN)
    }
}

/// The scanner has checked these bytes, so this can't fail.
fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or("")
}

pub(crate) fn to_event<'a>(buffer: &'a [u8], token: Token) -> Event<'a> {
    let raw = &buffer[token.start..token.end];
    match token.kind {
        Kind::BeginObject => Event::BeginObject,
        Kind::EndObject => Event::EndObject,
        Kind::BeginArray => Event::BeginArray,
        Kind::EndArray => Event::EndArray,
        Kind::Key => Event::Key(Text { raw, escaped: token.flag }),
        Kind::String => Event::String(Text { raw, escaped: token.flag }),
        Kind::Number => Event::Number(Number { raw, integer: token.flag }),
        Kind::True => Event::Bool(true),
        Kind::False => Event::Bool(false),
        Kind::Null => Event::Null,
    }
}

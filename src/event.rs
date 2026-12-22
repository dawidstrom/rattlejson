use crate::machine::{hex4, Kind, Token};

/// The powers of ten that an `f64` holds exactly.
const POWERS: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17,
    1e18, 1e19, 1e20, 1e21, 1e22,
];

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

    pub(crate) fn raw(&self) -> &'a [u8] {
        self.raw
    }

    /// Whether it is written with no fraction or exponent.
    pub fn is_integer(&self) -> bool {
        self.integer
    }

    /// Its value, if it is written as an integer and fits.
    pub fn as_i64(&self) -> Option<i64> {
        if !self.integer {
            return None;
        }
        // 18 digits always fit.
        if self.raw.len() <= 18 {
            let negative = self.raw[0] == b'-';
            let size = whole(&self.raw[negative as usize..]) as i64;
            return Some(if negative { -size } else { size });
        }
        self.as_str().parse::<i64>().ok()
    }

    /// Its value, if it is written as an integer and fits.
    pub fn as_u64(&self) -> Option<u64> {
        if !self.integer {
            return None;
        }
        // 19 digits always fit.
        if self.raw.len() <= 19 && self.raw[0] != b'-' {
            return Some(whole(self.raw));
        }
        self.as_str().parse::<u64>().ok()
    }

    /// The nearest `f64`. A number that is too large gives an infinity.
    pub fn as_f64(&self) -> f64 {
        match short_float(self.raw) {
            Some(value) => value,
            None => self.as_str().parse::<f64>().unwrap_or(f64::NAN),
        }
    }
}

/// The value of at most 19 digits.
fn whole(digits: &[u8]) -> u64 {
    let mut value = 0u64;
    for &byte in digits {
        value = value * 10 + (byte - b'0') as u64;
    }
    value
}

/// A number's value, if one rounded operation on exact values gives it.
///
/// That holds when its digits, read as an integer, and the power of ten that scales them are both
/// exact. The result is then the nearest `f64`, since the hardware rounds correctly.
fn short_float(raw: &[u8]) -> Option<f64> {
    // 19 digits always fit in a `u64`.
    if raw.len() > 19 {
        return None;
    }
    let negative = raw[0] == b'-';
    let mut at = negative as usize;
    let mut digits = 0u64;
    let mut power = 0i32;
    let mut fraction = false;
    while at < raw.len() {
        let byte = raw[at];
        if byte >= b'0' && byte <= b'9' {
            digits = digits * 10 + (byte - b'0') as u64;
            power -= fraction as i32;
        } else if byte == b'.' {
            fraction = true;
        } else {
            power += short_exponent(&raw[at + 1..])?;
            break;
        }
        at += 1;
    }
    if digits > 1 << 53 || power < -22 || power > 22 {
        return None;
    }
    let digits = digits as f64;
    let value = if power < 0 { digits / POWERS[-power as usize] } else { digits * POWERS[power as usize] };
    Some(if negative { -value } else { value })
}

/// An exponent of at most three digits.
fn short_exponent(raw: &[u8]) -> Option<i32> {
    let signed = raw[0] == b'-' || raw[0] == b'+';
    let digits = &raw[signed as usize..];
    if digits.len() > 3 {
        return None;
    }
    let size = whole(digits) as i32;
    Some(if raw[0] == b'-' { -size } else { size })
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

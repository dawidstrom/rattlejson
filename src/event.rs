use crate::machine::{hex4, load, stops, Kind, Token};
use crate::vector::{skip_text, WIDTH};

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
        if self.escaped {
            decode_escapes(self.raw, out);
        } else {
            out.push_str(text(self.raw));
        }
    }
}

// Apart, so that code that decodes doesn't grow by all of this.
#[inline(never)]
fn decode_escapes(raw: &[u8], out: &mut String) {
    let checked = text(raw);
    let mut i = 0;
    loop {
        let plain = i;
        i = next_escape(raw, i);
        out.push_str(&checked[plain..i]);
        if i == raw.len() {
            return;
        }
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

/// The place of the first backslash at or after `from`, or the end.
fn next_escape(raw: &[u8], from: usize) -> usize {
    let mut at = from;
    if raw.len() - at >= WIDTH {
        // Between a string's quotes, all that this can stop at is a backslash.
        at = skip_text(raw, at).0;
    }
    while raw.len() - at >= 8 {
        let stops = stops(load(raw, at));
        if stops != 0 {
            return at + (stops.trailing_zeros() / 8) as usize;
        }
        at += 8;
    }
    while at < raw.len() && raw[at] != b'\\' {
        at += 1;
    }
    at
}

/// The value of at most 19 digits.
fn whole(digits: &[u8]) -> u64 {
    more_digits(digits, 0, 0).1
}

/// Reads digits from `from` on, as if they came right after those of `value`. Gives the place of the
/// first other byte. More than 19 digits in all give a wrong value.
#[inline(always)]
fn more_digits(raw: &[u8], from: usize, value: u64) -> (usize, u64) {
    let mut at = from;
    let mut value = value;
    while raw.len() - at >= 8 {
        match eight_digits(load(raw, at)) {
            Some(eight) => value = value.wrapping_mul(100_000_000).wrapping_add(eight),
            None => break,
        }
        at += 8;
    }
    while at < raw.len() {
        let digit = raw[at].wrapping_sub(b'0');
        if digit > 9 {
            break;
        }
        value = value.wrapping_mul(10).wrapping_add(digit as u64);
        at += 1;
    }
    (at, value)
}

/// The value of eight digits, the first of which is the lowest byte, if they are all digits.
#[inline(always)]
fn eight_digits(word: u64) -> Option<u64> {
    let highs = 0xF0F0_F0F0_F0F0_F0F0;
    // Adding 6 carries out of the low half of `:` to `?`, which share their high half with digits.
    let carried = word.wrapping_add(0x0606_0606_0606_0606);
    if (word & highs) | (carried & highs) >> 4 != 0x3333_3333_3333_3333 {
        return None;
    }
    // Each step joins neighbours: digits to pairs, pairs to fours, fours to eight.
    let pairs = (word & 0x0F0F_0F0F_0F0F_0F0F).wrapping_mul(10 << 8 | 1) >> 8;
    let fours = (pairs & 0x00FF_00FF_00FF_00FF).wrapping_mul(100 << 16 | 1) >> 16;
    Some((fours & 0x0000_FFFF_0000_FFFF).wrapping_mul(10000 << 32 | 1) >> 32)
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
    let (mut at, mut digits) = more_digits(raw, negative as usize, 0);
    let mut power = 0i32;
    if at < raw.len() && raw[at] == b'.' {
        let fraction = at + 1;
        (at, digits) = more_digits(raw, fraction, digits);
        power = -((at - fraction) as i32);
    }
    if at < raw.len() {
        power += short_exponent(&raw[at + 1..])?;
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

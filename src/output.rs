use crate::machine::{load, stops};

/// Bytes that are waiting to be passed on.
///
/// Most pieces of JSON are a few bytes long, and appending each to a `Vec` costs more than the
/// bytes do. So this makes room once for a whole value, and then stores into it. A store past that
/// room would panic.
pub(crate) struct Output {
    bytes: Vec<u8>,
    length: usize,
}

/// The most bytes that one byte of text can take: `\u001f`.
const LONGEST_ESCAPE: usize = 6;

/// The most room that `number` or `float` needs.
pub(crate) const NUMBER: usize = 40;

impl Output {
    pub fn new() -> Output {
        Output { bytes: Vec::new(), length: 0 }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.length]
    }

    pub fn clear(&mut self) {
        self.length = 0;
    }

    /// Makes room for `count` more bytes.
    #[inline(always)]
    pub fn reserve(&mut self, count: usize) {
        if self.bytes.len() - self.length < count {
            self.grow(count);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, count: usize) {
        let size = (self.bytes.len() * 2).max(self.length + count).max(256);
        self.bytes.resize(size, 0);
    }

    #[inline(always)]
    pub fn put(&mut self, byte: u8) {
        self.bytes[self.length] = byte;
        self.length += 1;
    }

    /// Copies bytes, for which there has to be room, and for 8 more.
    pub fn copy(&mut self, from: &[u8]) {
        let start = self.length;
        let count = from.len();
        if count > 32 {
            self.bytes[start..start + count].copy_from_slice(from);
        } else if count < 8 {
            store(&mut self.bytes, start, load_short(from));
        } else {
            let mut i = 0;
            while count - i > 8 {
                store(&mut self.bytes, start + i, load(from, i));
                i += 8;
            }
            // The last eight bytes may overlap the ones before.
            store(&mut self.bytes, start + count - 8, load(from, count - 8));
        }
        self.length = start + count;
    }

    /// How much room `escaped` needs for text of this length.
    pub fn escaped_room(length: usize) -> usize {
        // A whole word is stored even if only its first bytes count.
        length * LONGEST_ESCAPE + 8
    }

    /// Writes text with its escapes, for which there has to be room. A piece may start or end inside
    /// a character.
    pub fn escaped(&mut self, text: &[u8]) {
        let mut i = 0;
        let mut out = self.length;
        loop {
            // Copy eight bytes at a time while none of them needs an escape.
            while text.len() - i >= 8 {
                let word = load(text, i);
                store(&mut self.bytes, out, word);
                let stops = stops(word);
                if stops != 0 {
                    let plain = (stops.trailing_zeros() / 8) as usize;
                    i += plain;
                    out += plain;
                    break;
                }
                i += 8;
                out += 8;
            }
            let left = text.len() - i;
            if left < 8 {
                // Do the same for the rest, unless one of its bytes needs an escape.
                let word = load_short(&text[i..]);
                if stops(word) & ((1 << (left * 8)) - 1) == 0 {
                    store(&mut self.bytes, out, word);
                    out += left;
                    break;
                }
            }
            let byte = text[i];
            i += 1;
            if byte >= 0x20 && byte != b'"' && byte != b'\\' {
                self.bytes[out] = byte;
                out += 1;
            } else {
                self.length = out;
                self.escape(byte);
                out = self.length;
            }
        }
        self.length = out;
    }

    #[inline(never)]
    fn escape(&mut self, byte: u8) {
        self.put(b'\\');
        match byte {
            b'"' | b'\\' => self.put(byte),
            b'\n' => self.put(b'n'),
            b'\r' => self.put(b'r'),
            b'\t' => self.put(b't'),
            _ => {
                let digits = b"0123456789abcdef";
                self.put(b'u');
                self.put(b'0');
                self.put(b'0');
                self.put(digits[(byte >> 4) as usize]);
                self.put(digits[(byte & 15) as usize]);
            }
        }
    }

    /// Writes a number of at most 20 digits, for which there has to be room.
    pub fn number(&mut self, value: u64) {
        let mut count = 1;
        let mut limit = 10u64;
        while count < 20 && value >= limit {
            count += 1;
            limit = if count < 20 { limit * 10 } else { limit };
        }
        self.digits(value, count);
    }

    /// Writes the last `count` digits of a number.
    fn digits(&mut self, value: u64, count: usize) {
        let start = self.length;
        let mut left = value;
        let mut at = start + count;
        while at > start {
            at -= 1;
            self.bytes[at] = b'0' + (left % 10) as u8;
            left /= 10;
        }
        self.length = start + count;
    }

    /// Writes a number that has few decimals just as `{:?}` would, or gives `false` and writes nothing.
    ///
    /// Two decimals of at most 15 digits never round to the same `f64`. So if one of them rounds to
    /// `value`, it is the shortest that does, and that is what `{:?}` looks for.
    pub fn short_float(&mut self, value: f64) -> bool {
        let size = value.abs();
        // The checks also keep out numbers that `{:?}` gives an exponent.
        if size < 1e-3 || size >= 1e9 {
            return false;
        }
        let millionths = (size * 1e6 + 0.5) as u64;
        // Both are exact, so this division gives the `f64` nearest to the decimal.
        if millionths as f64 / 1e6 != size {
            return false;
        }
        if value < 0.0 {
            self.put(b'-');
        }
        self.number(millionths / 1_000_000);
        self.put(b'.');
        let mut fraction = millionths % 1_000_000;
        let mut count = 6;
        while count > 1 && fraction % 10 == 0 {
            fraction /= 10;
            count -= 1;
        }
        self.digits(fraction, count);
        true
    }
}

/// Loads fewer than eight bytes, followed by zeros.
#[inline(always)]
fn load_short(bytes: &[u8]) -> u64 {
    let count = bytes.len();
    if count >= 4 {
        // The two halves may overlap, where they agree.
        let low = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64;
        let end = &bytes[count - 4..];
        let high = u32::from_le_bytes([end[0], end[1], end[2], end[3]]) as u64;
        low | high << ((count - 4) * 8)
    } else if count > 0 {
        let middle = count / 2;
        let last = count - 1;
        bytes[0] as u64 | (bytes[middle] as u64) << (middle * 8) | (bytes[last] as u64) << (last * 8)
    } else {
        0
    }
}

#[inline(always)]
fn store(bytes: &mut [u8], at: usize, word: u64) {
    bytes[at..at + 8].copy_from_slice(&word.to_le_bytes());
}

use crate::machine::{load, stops};
use crate::vector::{copy_text, WIDTH};

/// Bytes that are waiting to be passed on.
///
/// Most pieces of JSON are a few bytes long, and appending each to a `Vec` costs more than the
/// bytes do. So this makes room once for a whole value, and then stores into it. A store past that
/// room would panic.
///
/// The methods that store take the place to store at, and give the place after it. `set_len` ends a
/// value. Keeping `length` up to date in between would make each store wait for the one before.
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

    pub fn set_len(&mut self, length: usize) {
        self.length = length;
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
    pub fn put(&mut self, at: usize, byte: u8) -> usize {
        self.bytes[at] = byte;
        at + 1
    }

    /// Copies bytes, for which there has to be room, and for 8 more.
    pub fn copy(&mut self, at: usize, from: &[u8]) -> usize {
        let count = from.len();
        if count > 32 {
            self.bytes[at..at + count].copy_from_slice(from);
        } else if count < 8 {
            store(&mut self.bytes, at, load_short(from));
        } else {
            let mut i = 0;
            while count - i > 8 {
                store(&mut self.bytes, at + i, load(from, i));
                i += 8;
            }
            // The last eight bytes may overlap the ones before.
            store(&mut self.bytes, at + count - 8, load(from, count - 8));
        }
        at + count
    }

    /// How much room `escaped` needs for text of this length.
    pub fn escaped_room(length: usize) -> usize {
        // A whole word is stored even if only its first bytes count.
        length * LONGEST_ESCAPE + 8
    }

    /// Writes text with its escapes, for which there has to be room. A piece may start or end inside
    /// a character.
    #[inline(always)]
    pub fn escaped(&mut self, at: usize, text: &[u8]) -> usize {
        // Most keys are this short, and need no escape.
        let length = text.len();
        if length < 8 {
            let word = load_short(text);
            if stops(word) & ((1 << (length * 8)) - 1) == 0 {
                store(&mut self.bytes, at, word);
                return at + length;
            }
        }
        self.escaped_text(at, text)
    }

    #[inline(never)]
    fn escaped_text(&mut self, at: usize, text: &[u8]) -> usize {
        let mut i = 0;
        let mut out = at;
        loop {
            // Copy whole blocks, and then eight bytes at a time, while none needs an escape.
            if text.len() - i >= WIDTH {
                let plain = copy_text(&text[i..], &mut self.bytes[out..]);
                i += plain;
                out += plain;
            }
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
                    return out + left;
                }
            }
            let byte = text[i];
            i += 1;
            if byte >= 0x20 && byte != b'"' && byte != b'\\' {
                out = self.put(out, byte);
            } else {
                out = self.escape(out, byte);
            }
        }
    }

    #[inline(never)]
    fn escape(&mut self, at: usize, byte: u8) -> usize {
        self.bytes[at] = b'\\';
        let short = match byte {
            b'"' | b'\\' => byte,
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            _ => {
                let digits = b"0123456789abcdef";
                self.bytes[at + 1..at + 4].copy_from_slice(b"u00");
                self.bytes[at + 4] = digits[(byte >> 4) as usize];
                self.bytes[at + 5] = digits[(byte & 15) as usize];
                return at + 6;
            }
        };
        self.put(at + 1, short)
    }

    /// Writes a number, for which there has to be room, and for 8 more bytes.
    #[inline(always)]
    pub fn number(&mut self, at: usize, value: u64) -> usize {
        if value < 100 {
            // A tenth, rounded down.
            let tens = value * 103 >> 10;
            let two = (value >= 10) as usize;
            self.bytes[at] = b'0' + tens as u8;
            self.bytes[at + two] = b'0' + (value - tens * 10) as u8;
            at + 1 + two
        } else if value < EIGHT {
            self.up_to_eight(at, value)
        } else {
            self.long_number(at, value)
        }
    }

    #[inline(always)]
    fn up_to_eight(&mut self, at: usize, value: u64) -> usize {
        let text = eight_digits(value);
        // The lowest byte holds the first digit. The last one counts even if it is 0.
        let zeros = ((text & DIGITS | 1 << 56).trailing_zeros() / 8) as usize;
        store(&mut self.bytes, at, text >> (zeros * 8));
        at + 8 - zeros
    }

    #[inline(never)]
    fn long_number(&mut self, at: usize, value: u64) -> usize {
        let high = value / EIGHT;
        let middle = if high < EIGHT {
            self.up_to_eight(at, high)
        } else {
            let at = self.up_to_eight(at, high / EIGHT);
            store(&mut self.bytes, at, eight_digits(high % EIGHT));
            at + 8
        };
        store(&mut self.bytes, middle, eight_digits(value % EIGHT));
        middle + 8
    }

    /// Writes a number that has few decimals just as `{:?}` would, or gives `None` and writes nothing
    /// that counts.
    ///
    /// Two decimals of at most 15 digits never round to the same `f64`. So if one of them rounds to
    /// `value`, it is the shortest that does, and that is what `{:?}` looks for.
    pub fn short_float(&mut self, at: usize, value: f64) -> Option<usize> {
        let size = value.abs();
        // The checks also keep out numbers that `{:?}` gives an exponent.
        if size < 1e-3 || size >= 1e9 {
            return None;
        }
        let millionths = (size * 1e6 + 0.5) as u64;
        // Both are exact, so this division gives the `f64` nearest to the decimal.
        if millionths as f64 / 1e6 != size {
            return None;
        }
        self.bytes[at] = b'-';
        let whole = at + (value < 0.0) as usize;
        let point = self.number(whole, millionths / 1_000_000);
        self.bytes[point] = b'.';
        // Without its first two digits, which are 0.
        let fraction = eight_digits(millionths % 1_000_000) >> 16;
        store(&mut self.bytes, point + 1, fraction);
        // The first decimal counts even if it is 0.
        let count = 8 - ((fraction & DIGITS | 1).leading_zeros() / 8) as usize;
        Some(point + 1 + count)
    }
}

const EIGHT: u64 = 100_000_000;

/// The bits of each byte that tell the digits apart.
const DIGITS: u64 = 0x0F0F_0F0F_0F0F_0F0F;

/// The digits of a number below `EIGHT`, with zeros in front, as text whose first byte is the lowest.
///
/// It splits the number into halves, in lanes of one word, three times.
#[inline(always)]
fn eight_digits(value: u64) -> u64 {
    // Two lanes below 10000. Multiplying and shifting divides by 100.
    let fours = (value / 10000) | (value % 10000) << 32;
    let hundreds = (fours.wrapping_mul(10486) >> 20) & 0x0000_007F_0000_007F;
    // Four lanes below 100.
    let twos = hundreds | fours.wrapping_sub(hundreds.wrapping_mul(100)) << 16;
    let tens = (twos.wrapping_mul(103) >> 10) & 0x000F_000F_000F_000F;
    let ones = tens | twos.wrapping_sub(tens.wrapping_mul(10)) << 8;
    ones | 0x3030_3030_3030_3030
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

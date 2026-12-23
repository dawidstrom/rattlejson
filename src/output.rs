use crate::machine::{load, stops};
use crate::vector::{copy_ends, copy_text, WIDTH};

/// Bytes that are waiting to be passed on.
///
/// Most pieces of JSON are a few bytes long, and appending each to a `Vec` costs more than the
/// bytes do. So this makes room once for a whole value, and then stores into it. A store past that
/// room would panic.
///
/// Short values take a fast path in `Writer`, which checks for room once, with `is_fast`, and then
/// stores into a `window` of a fixed size. The first value never does, since the buffer is still empty.
///
/// The methods that store take the place to store at, and give the place after it. `set_len` ends a
/// value. Keeping `length` up to date in between would make each store wait for the one before.
pub(crate) struct Output {
    bytes: Vec<u8>,
    length: usize,
    /// Below this length, the fast paths may be used: there is room for `SHORT` more bytes, and the
    /// output is compact.
    fast_below: usize,
    compact: bool,
}

/// How much output is gathered before it is passed on.
pub(crate) const LIMIT: usize = 16 * 1024;

/// The room that a fast path needs. Any number that `number` or `short_float` writes fits as well.
pub(crate) const SHORT: usize = 64;

/// The longest text that a fast path takes.
pub(crate) const SHORT_TEXT: usize = 32;

/// The most bytes that one byte of text can take: `\u001f`.
const LONGEST_ESCAPE: usize = 6;

impl Output {
    pub fn new() -> Output {
        Output { bytes: Vec::new(), length: 0, fast_below: 0, compact: true }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.length]
    }

    /// Turns off the fast paths, which don't indent.
    pub fn not_compact(&mut self) {
        self.compact = false;
        self.fast_below = 0;
    }

    /// Whether a fast path may be used.
    #[inline(always)]
    pub fn is_fast(&self) -> bool {
        self.length < self.fast_below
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
        if self.compact {
            // A buffer that is due to be passed on isn't for the fast paths, which don't do that.
            self.fast_below = (size - SHORT).min(LIMIT);
        }
    }

    #[inline(always)]
    pub fn put(&mut self, at: usize, byte: u8) -> usize {
        self.bytes[at] = byte;
        at + 1
    }

    /// The room that a fast path may store into.
    #[inline(always)]
    pub fn window(&mut self) -> &mut [u8] {
        let at = self.length;
        &mut self.bytes[at..at + SHORT]
    }

    /// Copies bytes, for which there has to be room, and for 8 more.
    pub fn copy(&mut self, at: usize, from: &[u8]) -> usize {
        if from.len() <= SHORT_TEXT {
            return copy(&mut self.bytes, at, from);
        }
        let end = at + from.len();
        self.bytes[at..end].copy_from_slice(from);
        end
    }

    /// How much room `escaped` needs for text of this length.
    pub fn escaped_room(length: usize) -> usize {
        // A whole word is stored even if only its first bytes count.
        length * LONGEST_ESCAPE + 8
    }

    /// Writes text with its escapes, for which there has to be room. A piece may start or end inside
    /// a character.
    pub fn escaped(&mut self, at: usize, text: &[u8]) -> usize {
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
}

/// Writes a number, which takes up to 20 bytes, and needs room for 8 more.
#[inline(always)]
pub(crate) fn number(to: &mut [u8], at: usize, value: u64) -> usize {
    if value < 100 {
        // A tenth, rounded down.
        let tens = value * 103 >> 10;
        let two = (value >= 10) as usize;
        to[at] = b'0' + tens as u8;
        to[at + two] = b'0' + (value - tens * 10) as u8;
        at + 1 + two
    } else if value < EIGHT {
        up_to_eight(to, at, value)
    } else {
        long_number(to, at, value)
    }
}

#[inline(always)]
fn up_to_eight(to: &mut [u8], at: usize, value: u64) -> usize {
    let text = eight_digits(value);
    // The lowest byte holds the first digit. The last one counts even if it is 0.
    let zeros = ((text & DIGITS | 1 << 56).trailing_zeros() / 8) as usize;
    store(to, at, text >> (zeros * 8));
    at + 8 - zeros
}

#[inline(never)]
fn long_number(to: &mut [u8], at: usize, value: u64) -> usize {
    let high = value / EIGHT;
    let middle = if high < EIGHT {
        up_to_eight(to, at, high)
    } else {
        let at = up_to_eight(to, at, high / EIGHT);
        store(to, at, eight_digits(high % EIGHT));
        at + 8
    };
    store(to, middle, eight_digits(value % EIGHT));
    middle + 8
}

/// Writes a number that has few decimals just as `{:?}` would, or gives `None` and writes nothing
/// that counts.
///
/// Two decimals of at most 15 digits never round to the same `f64`. So if one of them rounds to
/// `value`, it is the shortest that does, and that is what `{:?}` looks for.
#[inline(always)]
pub(crate) fn short_float(to: &mut [u8], at: usize, value: f64) -> Option<usize> {
    let size = value.abs();
    // The checks also keep out numbers that `{:?}` gives an exponent, and NaN.
    if !(size >= 1e-3 && size < 1e9) {
        return None;
    }
    let millionths = (size * 1e6 + 0.5) as i64;
    // Both are exact, so this division gives the `f64` nearest to the decimal.
    if millionths as f64 / 1e6 != size {
        return longer_float(to, at, value);
    }
    let millionths = millionths as u64;
    to[at] = b'-';
    let whole = at + (value < 0.0) as usize;
    let point = number(to, whole, millionths / 1_000_000);
    to[point] = b'.';
    // Without its first two digits, which are 0.
    let fraction = eight_digits(millionths % 1_000_000) >> 16;
    store(to, point + 1, fraction);
    // The first decimal counts even if it is 0.
    let count = 8 - ((fraction & DIGITS | 1).leading_zeros() / 8) as usize;
    Some(point + 1 + count)
}

/// The same with seven to nine decimals, like coordinates have.
#[inline(never)]
fn longer_float(to: &mut [u8], at: usize, value: f64) -> Option<usize> {
    let size = value.abs();
    if size >= 1e6 {
        return None;
    }
    let billionths = (size * 1e9 + 0.5) as i64;
    if billionths as f64 / 1e9 != size {
        return None;
    }
    let billionths = billionths as u64;
    to[at] = b'-';
    let whole = at + (value < 0.0) as usize;
    let point = number(to, whole, billionths / 1_000_000_000);
    let fraction = billionths % 1_000_000_000;
    to[point] = b'.';
    to[point + 1] = b'0' + (fraction / EIGHT) as u8;
    let rest = eight_digits(fraction % EIGHT);
    store(to, point + 2, rest);
    let count = 8 - ((rest & DIGITS | 1).leading_zeros() / 8) as usize;
    Some(point + 2 + count)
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

/// Copies up to `SHORT_TEXT` bytes, and gives the place after them.
#[inline(always)]
pub(crate) fn copy(to: &mut [u8], at: usize, from: &[u8]) -> usize {
    let count = from.len();
    if count < 8 {
        store(to, at, load_short(from));
    } else if count <= 16 {
        store(to, at, load(from, 0));
        store(to, at + count - 8, load(from, count - 8));
    } else {
        // Always 32 bytes, in halves that may overlap.
        let end = count - 16;
        store(to, at, load(from, 0));
        store(to, at + 8, load(from, 8));
        store(to, at + end, load(from, end));
        store(to, at + end + 8, load(from, end + 8));
    }
    at + count
}

/// Copies up to `SHORT_TEXT` bytes, and says whether none of them needs an escape.
#[inline(always)]
pub(crate) fn plain(to: &mut [u8], at: usize, text: &[u8]) -> bool {
    let count = text.len();
    if count < 8 {
        let word = load_short(text);
        store(to, at, word);
        // The bytes after the text are set to ones, which need no escape.
        stops(word | u64::MAX << (count * 8)) == 0
    } else if count <= 16 {
        let first = load(text, 0);
        let last = load(text, count - 8);
        store(to, at, first);
        store(to, at + count - 8, last);
        stops(first) | stops(last) == 0
    } else {
        copy_ends(text, &mut to[at..at + count])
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
pub(crate) fn store(bytes: &mut [u8], at: usize, word: u64) {
    bytes[at..at + 8].copy_from_slice(&word.to_le_bytes());
}

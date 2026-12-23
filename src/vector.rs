//! The vector code. `std::simd` is unstable in Rust, so rustc has to be a nightly.
//!
//! The loops over blocks are functions of their own, for long text only. Inlined, they make their
//! caller prepare vectors whenever it runs, which costs more than most strings do.

use std::simd::prelude::*;

/// How many bytes of text are looked at together.
pub(crate) const WIDTH: usize = 32;

/// The same for short text.
pub(crate) const HALF: usize = 16;

type Block = Simd<u8, WIDTH>;
type Half = Simd<u8, HALF>;

/// Skips whole blocks of text, up to the first quote, backslash or control character. Gives the place
/// where it stopped, and whether it skipped bytes that aren't ASCII.
#[inline(never)]
pub(crate) fn skip_text(bytes: &[u8], from: usize) -> (usize, bool) {
    let mut at = from;
    let mut non_ascii = false;
    while bytes.len() - at >= WIDTH {
        let block = Block::from_slice(&bytes[at..at + WIDTH]);
        let stops = stops(block);
        let high = block.simd_ge(Block::splat(0x80)).to_bitmask();
        // Only the bytes before the first stop belong to the text for sure.
        non_ascii |= high & (stops ^ stops.wrapping_sub(1)) != 0;
        if stops != 0 {
            return (at + stops.trailing_zeros() as usize, non_ascii);
        }
        at += WIDTH;
    }
    (at, non_ascii)
}

/// Copies at least `WIDTH` bytes of text, up to the first byte that needs an escape, and says how many
/// bytes that was. It may store a block of which only the first bytes count.
#[inline(never)]
pub(crate) fn copy_text(from: &[u8], to: &mut [u8]) -> usize {
    let last = from.len() - WIDTH;
    let mut at = 0;
    loop {
        let block = Block::from_slice(&from[at..at + WIDTH]);
        block.copy_to_slice(&mut to[at..at + WIDTH]);
        let stops = stops(block);
        if stops != 0 {
            return at + stops.trailing_zeros() as usize;
        }
        if at == last {
            return from.len();
        }
        // The last block may overlap the one before.
        at = (at + WIDTH).min(last);
    }
}

/// Copies 16 to 32 bytes of text, and says whether none of them needs an escape.
#[inline(always)]
pub(crate) fn copy_ends(from: &[u8], to: &mut [u8]) -> bool {
    // The two halves may overlap.
    let end = from.len() - 16;
    let first = Half::from_slice(&from[..16]);
    let last = Half::from_slice(&from[end..end + 16]);
    first.copy_to_slice(&mut to[..16]);
    last.copy_to_slice(&mut to[end..end + 16]);
    let quote = Half::splat(b'"');
    let slash = Half::splat(b'\\');
    let control = Half::splat(0x20);
    let stops = first.simd_eq(quote) | first.simd_eq(slash) | first.simd_lt(control)
        | last.simd_eq(quote) | last.simd_eq(slash) | last.simd_lt(control);
    stops.to_bitmask() == 0
}

/// One bit for each quote, backslash or control character.
#[inline(always)]
fn stops(block: Block) -> u64 {
    let stops = block.simd_eq(Block::splat(b'"'))
        | block.simd_eq(Block::splat(b'\\'))
        | block.simd_lt(Block::splat(0x20));
    stops.to_bitmask()
}

/// How many bytes `digit_mask` looks at.
pub(crate) const DIGITS: usize = 16;

/// One bit for each byte that is a digit.
#[inline(always)]
pub(crate) fn digit_mask(bytes: &[u8], at: usize) -> u64 {
    let block = Simd::<u8, DIGITS>::from_slice(&bytes[at..at + DIGITS]);
    (block - Simd::splat(b'0')).simd_le(Simd::splat(9)).to_bitmask()
}

/// The size of the text at `at`, if it is ASCII, has no escapes, and ends within `HALF` bytes.
/// Otherwise `HALF`.
#[inline(always)]
pub(crate) fn short_text(bytes: &[u8], at: usize) -> usize {
    let block = Half::from_slice(&bytes[at..at + HALF]);
    let quotes = block.simd_eq(Half::splat(b'"')).to_bitmask();
    // Control characters wrap around, and end up above the ASCII ones as well.
    let others = block.simd_eq(Half::splat(b'\\')) | (block - Half::splat(0x20)).simd_ge(Half::splat(0x60));
    if quotes == 0 || others.to_bitmask() & quotes.wrapping_sub(1) & !quotes != 0 {
        return HALF;
    }
    quotes.trailing_zeros() as usize
}

/// The same as `digit_mask` for the last bytes, of which there are at most `DIGITS`. Bits past them
/// are 0.
pub(crate) fn last_digit_mask(bytes: &[u8], at: usize) -> u64 {
    let start = bytes.len() - DIGITS;
    digit_mask(bytes, start) >> (at - start)
}

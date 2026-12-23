//! The vector code. `std::simd` is unstable in Rust, so rustc has to be a nightly.
//!
//! The loops over blocks are functions of their own, for long text only. Inlined, they make their
//! caller prepare vectors whenever it runs, which costs more than most strings do.

use std::simd::prelude::*;

/// How many bytes of text are looked at together.
pub(crate) const WIDTH: usize = 32;

type Block = Simd<u8, WIDTH>;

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

/// Copies whole blocks of text, up to the first byte that needs an escape, and says how many bytes
/// that was. It may store a block of which only the first bytes count.
#[inline(never)]
pub(crate) fn copy_text(from: &[u8], to: &mut [u8]) -> usize {
    let mut at = 0;
    while from.len() - at >= WIDTH {
        let block = Block::from_slice(&from[at..at + WIDTH]);
        block.copy_to_slice(&mut to[at..at + WIDTH]);
        let stops = stops(block);
        if stops != 0 {
            return at + stops.trailing_zeros() as usize;
        }
        at += WIDTH;
    }
    at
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

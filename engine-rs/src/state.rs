//! Frontier state: one fixed-width code per frontier slot.
//!
//! Codes mirror `engine.py`:
//!   F  degree 0, non-terminal
//!   T  terminal (s or t), degree 0
//!   E  endpoint of an open fragment whose other end is a terminal
//!   D  done (degree 2, or a terminal with its single edge)
//!   X  inert (left the frontier in the last row)
//!   j  endpoint of an open fragment whose other end is frontier slot j
//!
//! A slot code is one `u8`: 0..=4 for F/T/E/D/X and `PARTNER_BASE + j` for a
//! partner link. Fixed width keeps the representation directly rankable, which
//! is what the implicit-indexing stage needs.

use std::fmt::Write as _;

/// Widest frontier this build supports (grid side <= 24 vertices, i.e. N <= 23).
pub const MAX_SLOTS: usize = 24;

pub const F: u8 = 0;
pub const T: u8 = 1;
pub const E: u8 = 2;
pub const D: u8 = 3;
pub const X: u8 = 4;
pub const PARTNER_BASE: u8 = 5;

/// True for codes that carry no dangling fragment (`F`, `D`, `X`).
#[inline]
pub fn is_settled(code: u8) -> bool {
    code == F || code == D || code == X
}

#[inline]
pub fn partner_code(slot: usize) -> u8 {
    PARTNER_BASE + slot as u8
}

/// Slot index if `code` is a partner link, else `None`.
#[inline]
pub fn partner_of(code: u8) -> Option<usize> {
    (code >= PARTNER_BASE).then(|| (code - PARTNER_BASE) as usize)
}

/// Slots beyond `ncols` are held at `F` so equal frontiers hash equal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State([u8; MAX_SLOTS]);

impl State {
    pub fn new(slots: &[u8]) -> Self {
        assert!(slots.len() <= MAX_SLOTS, "frontier wider than MAX_SLOTS");
        let mut s = State([F; MAX_SLOTS]);
        s.0[..slots.len()].copy_from_slice(slots);
        s
    }

    #[inline]
    pub fn get(&self, i: usize) -> u8 {
        self.0[i]
    }

    #[inline]
    pub fn set(&mut self, i: usize, code: u8) {
        self.0[i] = code;
    }

    /// Codes for the first `ncols` slots.
    pub fn slots(&self, ncols: usize) -> &[u8] {
        &self.0[..ncols]
    }

    /// `F,3,E,1,D`-style rendering, the exchange format shared with the
    /// Python reference dump.
    pub fn canonical(&self, ncols: usize) -> String {
        let mut out = String::with_capacity(ncols * 2);
        for (i, &code) in self.0[..ncols].iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            match code {
                F => out.push('F'),
                T => out.push('T'),
                E => out.push('E'),
                D => out.push('D'),
                X => out.push('X'),
                _ => write!(out, "{}", code - PARTNER_BASE).expect("string write"),
            }
        }
        out
    }
}

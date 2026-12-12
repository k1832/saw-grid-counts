//! Stage M0b compact frontier code: two bits per slot, plus one blocked marker.
//!
//! Planarity makes fragment endpoints nested, so a partner index is redundant:
//! a slot only needs to say whether it holds the left end `(` or the right end
//! `)` of a fragment, or no fragment at all (`.`). The fragment attached to a
//! terminal keeps its frontier endpoint as an *unmatched* `)`, which is how the
//! M0a codes `T` and `E` both land here.
//!
//! Reading a code left to right with a running height `h` (`(` = +1, `)` = -1,
//! `.` = 0), a code of width `w` is valid when `h` starts at `h0`, never goes
//! negative and ends at 0. `h0` is the number of unmatched `)`, i.e. the number
//! of terminal-linked fragments: 1 for the whole sweep up to the moment the far
//! terminal `t` enters the frontier, 2 afterwards.
//!
//! One extra bit carries the `*` ("blocked") marker of Iwashita et al.: a slot
//! that is already interior to a fragment (M0a's `D`) and therefore cannot take
//! the horizontal edge to its right. Only the slot at the sweep's current
//! column can be in that condition, so a single flag plus a per-layer position
//! suffices — see `engine2::layer_plan`.

use crate::state::{D, E, F, State, T, X, partner_of};

/// `.` — no open fragment at this slot.
pub const DOT: u8 = 0;
/// `(` — left endpoint of a fragment.
pub const OPEN: u8 = 1;
/// `)` — right endpoint of a fragment.
pub const CLOSE: u8 = 2;

/// Widest frontier the 2-bit packing supports in a `u64`.
pub const MAX_WIDTH: usize = 32;

/// A compact frontier state: the packed code plus the blocked marker.
///
/// The position the marker refers to is a property of the sweep layer, not of
/// the state, so it is not stored here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Compact {
    pub code: u64,
    pub blocked: bool,
}

impl Compact {
    pub fn new(code: u64, blocked: bool) -> Self {
        Compact { code, blocked }
    }

    /// `.()` rendering, slot 0 leftmost, with the blocked slot shown as `*`.
    pub fn render(&self, width: usize, bp: Option<usize>) -> String {
        (0..width)
            .map(|i| {
                if self.blocked && bp == Some(i) {
                    '*'
                } else {
                    match sym(self.code, i) {
                        DOT => '.',
                        OPEN => '(',
                        CLOSE => ')',
                        _ => '?',
                    }
                }
            })
            .collect()
    }
}

#[inline]
pub fn sym(code: u64, i: usize) -> u8 {
    ((code >> (2 * i)) & 3) as u8
}

#[inline]
pub fn with_sym(code: u64, i: usize, s: u8) -> u64 {
    (code & !(3u64 << (2 * i))) | ((s as u64) << (2 * i))
}

/// True when `code` is a well-formed width-`width` code for start height `h0`.
pub fn is_valid(code: u64, width: usize, h0: usize) -> bool {
    if width < MAX_WIDTH && (code >> (2 * width)) != 0 {
        return false;
    }
    let mut h = h0 as i32;
    for i in 0..width {
        match sym(code, i) {
            DOT => {}
            OPEN => h += 1,
            CLOSE => {
                h -= 1;
                if h < 0 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    h == 0
}

/// Where the fragment occupying slot `i` ends, other than at `i` itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FarEnd {
    /// The fragment's other end is a terminal (M0a's `T`/`E`).
    Terminal,
    /// The fragment's other end is frontier slot `p` (possibly `i` itself, when
    /// slot `i` holds no fragment yet and the new edge starts one there).
    Slot(usize),
}

/// Bracket masks of a code: one bit at each occupied slot's even bit position.
///
/// `.` and the unused fourth symbol are both excluded, exactly as the `_ => {}`
/// arm of the per-slot scans did. Iterating the set bits then visits only the
/// slots that hold a fragment endpoint — a handful of a 25-slot frontier —
/// instead of every slot in range.
#[inline]
fn brackets(code: u64) -> (u64, u64) {
    const EVEN: u64 = 0x5555_5555_5555_5555;
    let lo = code & EVEN;
    let hi = (code >> 1) & EVEN;
    (lo & !hi, hi & !lo)
}

/// Slot holding the `)` that matches the `(` at slot `i`.
#[inline]
pub fn match_right(code: u64, width: usize, i: usize) -> Option<usize> {
    let after = 2 * (i + 1);
    if after >= 64 {
        return None;
    }
    let (open, close) = brackets(code);
    let upper = if width >= MAX_WIDTH {
        u64::MAX
    } else {
        (1u64 << (2 * width)) - 1
    };
    let mut bits = (open | close) & upper & !((1u64 << after) - 1);
    let mut depth = 0i32;
    while bits != 0 {
        let k = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        if (close >> k) & 1 == 1 {
            if depth == 0 {
                return Some(k / 2);
            }
            depth -= 1;
        } else {
            depth += 1;
        }
    }
    None
}

/// Slot holding the `(` that matches the `)` at slot `i`, if it is matched at
/// all; `None` marks an unmatched `)`, i.e. a terminal-linked fragment.
#[inline]
pub fn match_left(code: u64, i: usize) -> Option<usize> {
    if i == 0 {
        return None;
    }
    let (open, close) = brackets(code);
    // `i == MAX_WIDTH` is every slot the code has; anything past that is a
    // caller error either way, but a masked 64-bit shift would answer it
    // wrongly and silently, so say "all of them" instead.
    let below = if i >= MAX_WIDTH {
        u64::MAX
    } else {
        (1u64 << (2 * i)) - 1
    };
    let mut bits = (open | close) & below;
    let mut depth = 0i32;
    while bits != 0 {
        let k = 63 - bits.leading_zeros() as usize;
        bits &= !(1u64 << k);
        if (open >> k) & 1 == 1 {
            if depth == 0 {
                return Some(k / 2);
            }
            depth -= 1;
        } else {
            depth += 1;
        }
    }
    None
}

/// The M0a `absorb_endpoint` question, answered from the compact code.
#[inline]
pub fn far_end(code: u64, width: usize, i: usize) -> FarEnd {
    match sym(code, i) {
        DOT => FarEnd::Slot(i),
        OPEN => FarEnd::Slot(match_right(code, width, i).expect("valid code: `(` is matched")),
        _ => match match_left(code, i) {
            Some(p) => FarEnd::Slot(p),
            None => FarEnd::Terminal,
        },
    }
}

/// Deletes slot `p`, giving a width-`width - 1` code.
///
/// Used for the blocked sub-space: a valid blocked state is a valid main code
/// whose blocked slot holds `.`, and dropping that zero-height step bijects the
/// blocked states of width `w` onto the main states of width `w - 1`.
#[inline]
pub fn elide(code: u64, p: usize) -> u64 {
    debug_assert!(p + 1 < MAX_WIDTH, "slot {p} leaves no room to shift");
    let low = code & ((1u64 << (2 * p)) - 1);
    low | ((code >> (2 * p + 2)) << (2 * p))
}

/// Inverse of [`elide`]: reinserts a `.` at slot `p`.
#[inline]
pub fn unelide(code: u64, p: usize) -> u64 {
    debug_assert!(p + 1 < MAX_WIDTH, "slot {p} leaves no room to shift");
    let low = code & ((1u64 << (2 * p)) - 1);
    low | ((code >> (2 * p)) << (2 * p + 2))
}

/// Projects an M0a mate-state onto its compact code.
///
/// `bp` is the layer's blocked-candidate slot (see `engine2::layer_plan`). The
/// map is deliberately many-to-one: `F`/`D`/`X` all become `.` away from `bp`,
/// and `T`/`E` both become an unmatched `)`. Both merges are sound because the
/// merged M0a codes have identical futures under the M0a transition rules.
pub fn project(st: &State, width: usize, bp: Option<usize>) -> Compact {
    let mut code = 0u64;
    for i in 0..width {
        let s = match st.get(i) {
            F | D | X => DOT,
            T | E => CLOSE,
            c => {
                let j = partner_of(c).expect("non-settled, non-terminal code is a partner link");
                if j > i { OPEN } else { CLOSE }
            }
        };
        code |= (s as u64) << (2 * i);
    }
    Compact {
        code,
        blocked: bp.is_some_and(|p| st.get(p) == D),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motzkin::{code_count, motzkin};

    /// Brute-force count of valid codes, against the transfer-matrix count and
    /// (for `h0 = 1`) against the Motzkin closed form `M_{w+1} - M_w`.
    #[test]
    fn validity_matches_closed_form_to_width_12() {
        for width in 0..=12usize {
            for h0 in 0..=2usize {
                let mut brute = 0u64;
                for code in 0..1u64 << (2 * width) {
                    if is_valid(code, width, h0) {
                        brute += 1;
                    }
                }
                assert_eq!(brute, code_count(width, h0), "width {width}, h0 {h0}");
            }
            let closed = motzkin(width + 1) - motzkin(width);
            assert_eq!(u128::from(code_count(width, 1)), closed, "width {width}");
        }
    }

    #[test]
    fn blocked_subspace_bijects_onto_shorter_main_space() {
        // A blocked state is a valid code with `.` at the blocked slot; eliding
        // that slot is a bijection onto the width-(w-1) main codes.
        for width in 1..=10usize {
            for h0 in 1..=2usize {
                for p in 0..width {
                    let mut seen = std::collections::BTreeSet::new();
                    for code in 0..1u64 << (2 * width) {
                        if is_valid(code, width, h0) && sym(code, p) == DOT {
                            let e = elide(code, p);
                            assert!(is_valid(e, width - 1, h0));
                            assert_eq!(unelide(e, p), code);
                            seen.insert(e);
                        }
                    }
                    assert_eq!(seen.len() as u64, code_count(width - 1, h0));
                }
            }
        }
    }

    /// The bit-scan matchers against the per-slot scans they replaced.
    ///
    /// Exhaustive over every 7-slot word, valid or not — `match_right` and
    /// `match_left` are called on codes the sweep believes are valid, but the
    /// two implementations must agree everywhere or "valid" is doing work the
    /// comment does not claim.
    #[test]
    fn bit_scan_matching_agrees_with_the_per_slot_scan() {
        fn slow_right(code: u64, width: usize, i: usize) -> Option<usize> {
            let mut depth = 0i32;
            for k in i + 1..width {
                match sym(code, k) {
                    OPEN => depth += 1,
                    CLOSE => {
                        if depth == 0 {
                            return Some(k);
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
            None
        }
        fn slow_left(code: u64, i: usize) -> Option<usize> {
            let mut depth = 0i32;
            for k in (0..i).rev() {
                match sym(code, k) {
                    CLOSE => depth += 1,
                    OPEN => {
                        if depth == 0 {
                            return Some(k);
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
            None
        }
        let width = 7;
        for code in 0..1u64 << (2 * width) {
            for i in 0..width {
                assert_eq!(
                    match_right(code, width, i),
                    slow_right(code, width, i),
                    "match_right({code:#x}, {width}, {i})"
                );
                assert_eq!(
                    match_left(code, i),
                    slow_left(code, i),
                    "match_left({code:#x}, {i})"
                );
            }
        }
    }

    #[test]
    fn matching_is_consistent_with_heights() {
        for code in 0..1u64 << 12 {
            if !is_valid(code, 6, 1) {
                continue;
            }
            for i in 0..6 {
                match sym(code, i) {
                    OPEN => {
                        let m = match_right(code, 6, i).expect("matched");
                        assert_eq!(sym(code, m), CLOSE);
                        assert_eq!(match_left(code, m), Some(i));
                    }
                    CLOSE => {
                        if let Some(m) = match_left(code, i) {
                            assert_eq!(sym(code, m), OPEN);
                            assert_eq!(match_right(code, 6, m), Some(i));
                        }
                    }
                    _ => {}
                }
            }
            // exactly h0 unmatched `)`
            let unmatched = (0..6)
                .filter(|&i| sym(code, i) == CLOSE && match_left(code, i).is_none())
                .count();
            assert_eq!(unmatched, 1);
        }
    }

    #[test]
    fn project_maps_m0a_codes_as_documented() {
        use crate::state::{PARTNER_BASE, State};
        // F, D, X -> `.`; T, E -> `)`; partner pair (1,3) -> `(` at 1, `)` at 3.
        let st = State::new(&[F, PARTNER_BASE + 3, T, PARTNER_BASE + 1, D, X, E]);
        let c = project(&st, 7, Some(4));
        assert_eq!(c.render(7, Some(4)), ".())*.)");
        assert!(c.blocked);
        assert!(is_valid(c.code, 7, 2));
        // Without the blocked position the `D` is indistinguishable from `F`.
        assert!(!project(&st, 7, Some(0)).blocked);
    }
}

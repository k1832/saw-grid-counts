//! Minimal perfect hashing of compact frontier codes, by the half-split rank of
//! Iwashita et al. (TCS-TR-A-13-64 §4.2, eq. 6-8).
//!
//! A width-`w` main code is split at `m = w / 2`. The left subcode is a route
//! from height `h0` to some height `h`, the right subcode a route from `h` back
//! to 0 — and `h` is *determined* by the right subcode (it is the excess of `)`
//! over `(` in it), which is what lets one flat table serve every `h`. So both
//! halves are plain lookup tables indexed by the raw 2-bit-per-slot subcode,
//! and
//!
//! ```text
//! rank(l || r) = base[h] + index_of(l) * |R_h| + index_of(r)
//! ```
//!
//! is two loads and a multiply-add. Table volume is `4^m + 4^(w-m) ~ 2^(w+1)`
//! entries, negligible beside the count array.
//!
//! Blocked states reuse the same machinery at width `w - 1` (the blocked slot
//! holds `.` and is elided), offset past the main block, so
//! `rank` is a bijection onto `0 .. M_{w+1} - M_{w-1}` exactly as in eq. 4.
//!
//! The families are built per column: `bp`, the blocked-candidate slot, is what
//! the blocked block is indexed against, while the main block's rank is the same
//! function at every column. That is the shape the TR's in-place update (§4.1,
//! eq. 5) is stated over — but nothing here demonstrates that the `phi_j`
//! compatibility conditions hold, so treat "ready for in-place" as untested.

use crate::state2::{Compact, MAX_WIDTH, elide, is_valid, sym, unelide};

const INVALID: u8 = u8::MAX;

/// Half-split rank tables for the main (unblocked) codes of one width/height.
#[derive(Debug)]
pub struct HalfTables {
    width: usize,
    h0: usize,
    m: usize,
    l_h: Vec<u8>,
    l_idx: Vec<u32>,
    r_h: Vec<u8>,
    r_idx: Vec<u32>,
    l_list: Vec<Vec<u32>>,
    r_list: Vec<Vec<u32>>,
    cnt_r: Vec<u64>,
    base: Vec<u64>,
    total: u64,
}

impl HalfTables {
    pub fn new(width: usize, h0: usize) -> Self {
        assert!(width <= MAX_WIDTH, "width beyond the 2-bit packing");
        assert!(width <= 26, "half-split tables would need > 4^13 entries");
        let m = width / 2;
        let rw = width - m;
        let hmax = (h0 + m).min(rw);
        let lsize = 1usize << (2 * m);
        let rsize = 1usize << (2 * rw);

        let mut r_h = vec![INVALID; rsize];
        let mut r_idx = vec![0u32; rsize];
        let mut r_list: Vec<Vec<u32>> = vec![Vec::new(); hmax + 1];
        for r in 0..rsize {
            let code = r as u64;
            // The start height is forced: it is the net drop over the half.
            let Some(h) = start_height(code, rw) else {
                continue;
            };
            if h > hmax || !is_valid(code, rw, h) {
                continue;
            }
            r_h[r] = h as u8;
            r_idx[r] = r_list[h].len() as u32;
            r_list[h].push(r as u32);
        }
        let cnt_r: Vec<u64> = r_list.iter().map(|v| v.len() as u64).collect();

        let mut l_h = vec![INVALID; lsize];
        let mut l_idx = vec![0u32; lsize];
        let mut l_list: Vec<Vec<u32>> = vec![Vec::new(); hmax + 1];
        for l in 0..lsize {
            let Some(h) = end_height(l as u64, m, h0) else {
                continue;
            };
            // Drop left halves no right half can complete, so the index stays
            // dense and the enumeration order below has no gaps.
            if h > hmax || cnt_r[h] == 0 {
                continue;
            }
            l_h[l] = h as u8;
            l_idx[l] = l_list[h].len() as u32;
            l_list[h].push(l as u32);
        }

        let mut base = vec![0u64; hmax + 2];
        for h in 0..=hmax {
            base[h + 1] = base[h] + l_list[h].len() as u64 * cnt_r[h];
        }
        let total = base[hmax + 1];

        HalfTables {
            width,
            h0,
            m,
            l_h,
            l_idx,
            r_h,
            r_idx,
            l_list,
            r_list,
            cnt_r,
            base,
            total,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn h0(&self) -> usize {
        self.h0
    }

    /// Number of valid main codes, i.e. the image size of [`HalfTables::rank`].
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Rank of a **valid** width-`width`, start-height-`h0` code.
    ///
    /// Validity is a precondition, checked only under `debug_assert`: in a
    /// release build an invalid code either indexes `base` out of range or, if
    /// only the right half is wrong, silently returns some other state's slot.
    /// Every caller here feeds it a successor produced by `engine2::expand2`,
    /// and the differential gate runs with debug assertions on.
    #[inline]
    pub fn rank(&self, code: u64) -> u64 {
        let l = (code & ((1u64 << (2 * self.m)) - 1)) as usize;
        let r = (code >> (2 * self.m)) as usize;
        let h = self.l_h[l];
        debug_assert!(h != INVALID && self.r_h[r] == h, "rank of an invalid code");
        let h = h as usize;
        self.base[h] + u64::from(self.l_idx[l]) * self.cnt_r[h] + u64::from(self.r_idx[r])
    }

    pub fn unrank(&self, idx: u64) -> u64 {
        assert!(idx < self.total, "rank out of range");
        let h = self
            .base
            .partition_point(|&b| b <= idx)
            .checked_sub(1)
            .expect("base[0] == 0");
        let off = idx - self.base[h];
        let (il, ir) = (off / self.cnt_r[h], off % self.cnt_r[h]);
        u64::from(self.l_list[h][il as usize])
            | (u64::from(self.r_list[h][ir as usize]) << (2 * self.m))
    }

    /// Visits every main code in rank order, without materialising a state list
    /// (TR §4.3): two nested linear scans over the per-height half lists.
    pub fn for_each(&self, mut f: impl FnMut(u64, u64)) {
        for (h, ls) in self.l_list.iter().enumerate() {
            let cr = self.cnt_r[h];
            if cr == 0 {
                continue;
            }
            for (il, &l) in ls.iter().enumerate() {
                let row = self.base[h] + il as u64 * cr;
                for (ir, &r) in self.r_list[h].iter().enumerate() {
                    f(
                        row + ir as u64,
                        u64::from(l) | (u64::from(r) << (2 * self.m)),
                    );
                }
            }
        }
    }
}

/// Start height forced on a half that must end at 0: `#) - #(`.
fn start_height(code: u64, width: usize) -> Option<usize> {
    let mut net = 0i32;
    for i in 0..width {
        match sym(code, i) {
            crate::state2::DOT => {}
            crate::state2::OPEN => net -= 1,
            crate::state2::CLOSE => net += 1,
            _ => return None,
        }
    }
    usize::try_from(net).ok()
}

/// Height reached after a half that starts at `h0`, or `None` if it dips below
/// zero or contains the unused fourth symbol.
fn end_height(code: u64, width: usize, h0: usize) -> Option<usize> {
    let mut h = h0 as i32;
    for i in 0..width {
        match sym(code, i) {
            crate::state2::DOT => {}
            crate::state2::OPEN => h += 1,
            crate::state2::CLOSE => {
                h -= 1;
                if h < 0 {
                    return None;
                }
            }
            _ => return None,
        }
    }
    usize::try_from(h).ok()
}

/// One sweep layer's state space: main codes plus, when the layer has a
/// blocked-candidate slot, the blocked codes indexed after them.
#[derive(Clone, Copy, Debug)]
pub struct Indexer<'a> {
    pub width: usize,
    pub h0: usize,
    pub bp: Option<usize>,
    main: &'a HalfTables,
    elided: &'a HalfTables,
}

impl<'a> Indexer<'a> {
    pub fn new(main: &'a HalfTables, elided: &'a HalfTables, bp: Option<usize>) -> Self {
        debug_assert_eq!(main.h0, elided.h0);
        debug_assert_eq!(main.width, elided.width + 1);
        Indexer {
            width: main.width,
            h0: main.h0,
            bp,
            main,
            elided,
        }
    }

    pub fn size(&self) -> u64 {
        self.main.total()
            + if self.bp.is_some() {
                self.elided.total()
            } else {
                0
            }
    }

    #[inline]
    pub fn rank(&self, st: Compact) -> u64 {
        if st.blocked {
            let p = self
                .bp
                .expect("blocked state in a layer with no blocked slot");
            debug_assert_eq!(sym(st.code, p), crate::state2::DOT);
            self.main.total() + self.elided.rank(elide(st.code, p))
        } else {
            self.main.rank(st.code)
        }
    }

    pub fn unrank(&self, idx: u64) -> Compact {
        if idx < self.main.total() {
            Compact::new(self.main.unrank(idx), false)
        } else {
            let p = self.bp.expect("rank out of range");
            Compact::new(
                unelide(self.elided.unrank(idx - self.main.total()), p),
                true,
            )
        }
    }

    /// Visits every state in rank order.
    pub fn for_each(&self, mut f: impl FnMut(u64, Compact)) {
        self.main
            .for_each(|rank, code| f(rank, Compact::new(code, false)));
        if let Some(p) = self.bp {
            let off = self.main.total();
            self.elided
                .for_each(|rank, code| f(off + rank, Compact::new(unelide(code, p), true)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motzkin::{code_count, layer_space};
    use crate::state2::MAX_WIDTH as _MAX;

    #[test]
    fn rank_is_a_minimal_perfect_hash_to_width_16() {
        for width in 1..=16usize {
            for h0 in 1..=2usize {
                let t = HalfTables::new(width, h0);
                assert_eq!(t.total(), code_count(width, h0), "width {width}, h0 {h0}");
                let mut seen = vec![false; t.total() as usize];
                let mut n = 0u64;
                t.for_each(|rank, code| {
                    assert!(is_valid(code, width, h0), "enumerated an invalid code");
                    assert_eq!(t.rank(code), rank, "for_each rank disagrees with rank()");
                    assert_eq!(t.unrank(rank), code, "unrank(rank(s)) != s");
                    assert!(!seen[rank as usize], "rank collision");
                    seen[rank as usize] = true;
                    n += 1;
                });
                assert_eq!(n, t.total());
                assert!(seen.iter().all(|&b| b), "image is not the full range");
            }
        }
    }

    /// Exhaustive check that the enumeration hits exactly the valid codes,
    /// small enough to brute-force the complement too.
    #[test]
    fn enumeration_equals_brute_force_to_width_10() {
        for width in 1..=10usize {
            for h0 in 1..=2usize {
                let t = HalfTables::new(width, h0);
                let mut got = std::collections::BTreeSet::new();
                t.for_each(|_, code| {
                    got.insert(code);
                });
                let want: std::collections::BTreeSet<u64> = (0..1u64 << (2 * width))
                    .filter(|&c| is_valid(c, width, h0))
                    .collect();
                assert_eq!(got, want, "width {width}, h0 {h0}");
            }
        }
    }

    #[test]
    fn indexer_covers_main_and_blocked_blocks() {
        for width in 2..=16usize {
            for h0 in 1..=2usize {
                let main = HalfTables::new(width, h0);
                let elided = HalfTables::new(width - 1, h0);
                for bp in [None, Some(0), Some(width / 2), Some(width - 1)] {
                    let ix = Indexer::new(&main, &elided, bp);
                    assert_eq!(ix.size(), layer_space(width, h0, bp.is_some()));
                    let mut seen = vec![false; ix.size() as usize];
                    ix.for_each(|rank, st| {
                        assert_eq!(ix.rank(st), rank);
                        assert_eq!(ix.unrank(rank), st);
                        assert!(!seen[rank as usize]);
                        seen[rank as usize] = true;
                    });
                    assert!(seen.iter().all(|&b| b));
                }
            }
        }
    }

    #[test]
    fn total_matches_the_motzkin_closed_form() {
        for width in 2..=20usize {
            let main = HalfTables::new(width, 1);
            let elided = HalfTables::new(width - 1, 1);
            let ix = Indexer::new(&main, &elided, Some(0));
            assert_eq!(
                u128::from(ix.size()),
                crate::motzkin::motzkin(width + 1) - crate::motzkin::motzkin(width - 1),
                "width {width}"
            );
        }
        assert_eq!(_MAX, 32);
    }
}

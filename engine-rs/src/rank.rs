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
//!
//! # Rows
//!
//! Fixing the left subcode fixes a *row*: `cnt_r[h]` consecutive ranks, one per
//! right subcode. Rows tile the whole index in row order, and every state of a
//! row agrees on the left half — including its `g`-code (TR §4.4). That is the
//! hook the parallel sweep hangs on: a partition of the rows is a partition of
//! the count array into contiguous, `split_at_mut`-able pieces.

use crate::state2::{Compact, MAX_WIDTH, elide, is_valid, sym, unelide};

const INVALID: u8 = u8::MAX;

/// One left subcode's slice of the rank space: the `cnt_r[h]` consecutive ranks
/// `l || r` for every right subcode `r` of the matching height.
///
/// Rows tile `0 .. total` in row order, which is what lets a layer hand out
/// disjoint `&mut` sub-slices of the count array without any unsafe code — see
/// [`crate::engine2`]'s parallel sweep.
#[derive(Clone, Copy, Debug)]
struct Row {
    start: u64,
    len: u64,
    h: u8,
    l: u32,
}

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
    rows: Vec<Row>,
    row_off: Vec<u64>,
    total: u64,
}

/// Widest frontier [`HalfTables`] will build.
///
/// The half tables hold `4^ceil(w/2)` entries each, so this is a memory
/// decision, not an encoding one: 168 MB per table at width 24, 670 MB at 26,
/// 2.7 GB at 28. Width 28 is `n = 28`, the `a(27)` frontier — the widest the
/// record targets need — and a sweep builds two tables (widths `w` and `w - 1`).
///
/// It is also the width at which the `u32` fields below stop being obviously
/// safe: a raw half subcode is `2 * ceil(w/2)` bits, so width 28 uses 28 of the
/// 32, width 30 uses 30, and width 32 would overflow. [`HalfTables::new`]
/// asserts that directly rather than relying on this constant.
pub const MAX_TABLE_WIDTH: usize = 28;

const _: () = {
    assert!(MAX_TABLE_WIDTH <= MAX_WIDTH);
    // A raw half subcode is 2 * ceil(w/2) bits and is stored in a `u32`.
    assert!(2 * MAX_TABLE_WIDTH.div_ceil(2) <= 32);
    // A count array of 2.8e9 slots (`N = 22`) is indexed as `usize` throughout,
    // and the ranks that address it are `u64`.
    assert!(size_of::<usize>() >= 8);
};

impl HalfTables {
    pub fn new(width: usize, h0: usize) -> Self {
        assert!(width <= MAX_WIDTH, "width beyond the 2-bit packing");
        assert!(
            width <= MAX_TABLE_WIDTH,
            "half-split tables for width {width} would need > 4^14 entries per half"
        );
        let m = width / 2;
        let rw = width - m;
        let hmax = (h0 + m).min(rw);
        let lsize = 1usize << (2 * m);
        let rsize = 1usize << (2 * rw);
        // `Row::l`, `l_idx` and `r_idx` are `u32`. The first holds a raw
        // `2 * m`-bit subcode, the other two hold indices bounded by `lsize`
        // and `rsize`, so every `as u32` below is lossless exactly when both
        // half sizes fit `u32`.
        assert!(
            lsize <= u32::MAX as usize && rsize <= u32::MAX as usize,
            "half subcodes of width {width} do not fit the u32 table fields"
        );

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

        let mut rows = Vec::new();
        let mut row_off = vec![0u64; hmax + 2];
        for h in 0..=hmax {
            row_off[h] = rows.len() as u64;
            for (il, &l) in l_list[h].iter().enumerate() {
                rows.push(Row {
                    start: base[h] + il as u64 * cnt_r[h],
                    len: cnt_r[h],
                    h: h as u8,
                    l,
                });
            }
        }
        row_off[hmax + 1] = rows.len() as u64;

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
            rows,
            row_off,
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

    /// Bytes of heap this table owns.
    ///
    /// Exact, not sampled: every field is a `Vec` of a `Copy` type, and the
    /// nested half lists are counted element by element. Reported per width by
    /// `src/bin/tables.rs`, because table volume is what sets the floor on a
    /// record-scale run's resident set before the count array is even
    /// allocated.
    pub fn heap_bytes(&self) -> usize {
        let flat = self.l_h.capacity()
            + self.r_h.capacity()
            + 4 * (self.l_idx.capacity() + self.r_idx.capacity())
            + 8 * (self.cnt_r.capacity() + self.base.capacity() + self.row_off.capacity())
            + std::mem::size_of::<Row>() * self.rows.capacity();
        let lists = self
            .l_list
            .iter()
            .chain(&self.r_list)
            .map(|v| 4 * v.capacity() + std::mem::size_of::<Vec<u32>>())
            .sum::<usize>();
        flat + lists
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

    /// First rank of each start-height block, with `total` as a final sentinel.
    ///
    /// The rank space is a concatenation of `l_list[h].len() * cnt_r[h]` blocks,
    /// one per height, and these are the seams between them — the indices a
    /// sampled round-trip test has to hit deliberately, since random draws
    /// almost never land on them.
    pub fn block_starts(&self) -> &[u64] {
        &self.base
    }

    /// Number of rows, i.e. of distinct left subcodes that some right subcode
    /// completes.
    pub fn num_rows(&self) -> usize {
        self.rows.len()
    }

    /// First rank of `row`. Rows are consecutive and cover `0 .. total`.
    #[inline]
    pub fn row_start(&self, row: usize) -> u64 {
        self.rows[row].start
    }

    /// Number of ranks in `row` (`cnt_r[h]` for the row's height).
    #[inline]
    pub fn row_len(&self, row: usize) -> u64 {
        self.rows[row].len
    }

    /// The left subcode every state in `row` shares.
    #[inline]
    pub fn row_left(&self, row: usize) -> u64 {
        u64::from(self.rows[row].l)
    }

    /// Splits [`HalfTables::rank`] into the row and the offset within it.
    #[inline]
    pub fn locate(&self, code: u64) -> (usize, u64) {
        let l = (code & ((1u64 << (2 * self.m)) - 1)) as usize;
        let r = (code >> (2 * self.m)) as usize;
        let h = self.l_h[l];
        debug_assert!(h != INVALID && self.r_h[r] == h, "rank of an invalid code");
        let row = self.row_off[h as usize] + u64::from(self.l_idx[l]);
        (row as usize, u64::from(self.r_idx[r]))
    }

    /// Visits `(offset within the row, code)` for every state of one row.
    pub fn for_each_row(&self, row: usize, mut f: impl FnMut(u64, u64)) {
        let Row { h, l, .. } = self.rows[row];
        let l = u64::from(l);
        for (ir, &r) in self.r_list[h as usize].iter().enumerate() {
            f(ir as u64, l | (u64::from(r) << (2 * self.m)));
        }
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

    /// Rows of the main block, then of the blocked block. Every row is a
    /// contiguous run of ranks and the rows tile `0 .. size()`, so splitting the
    /// count array row by row hands out disjoint `&mut` slices with no unsafe.
    pub fn num_rows(&self) -> usize {
        self.main.num_rows()
            + if self.bp.is_some() {
                self.elided.num_rows()
            } else {
                0
            }
    }

    #[inline]
    pub fn row_start(&self, row: usize) -> u64 {
        let nm = self.main.num_rows();
        if row < nm {
            self.main.row_start(row)
        } else {
            self.main.total() + self.elided.row_start(row - nm)
        }
    }

    #[inline]
    pub fn row_len(&self, row: usize) -> u64 {
        let nm = self.main.num_rows();
        if row < nm {
            self.main.row_len(row)
        } else {
            self.elided.row_len(row - nm)
        }
    }

    /// [`Indexer::rank`] split into the row and the offset within it.
    #[inline]
    pub fn locate(&self, st: Compact) -> (usize, u64) {
        if st.blocked {
            let p = self
                .bp
                .expect("blocked state in a layer with no blocked slot");
            debug_assert_eq!(sym(st.code, p), crate::state2::DOT);
            let (row, off) = self.elided.locate(elide(st.code, p));
            (self.main.num_rows() + row, off)
        } else {
            self.main.locate(st.code)
        }
    }

    /// Visits `(offset within the row, state)` for every state of one row.
    pub fn for_each_row(&self, row: usize, mut f: impl FnMut(u64, Compact)) {
        let nm = self.main.num_rows();
        if row < nm {
            self.main
                .for_each_row(row, |off, code| f(off, Compact::new(code, false)));
        } else {
            let p = self
                .bp
                .expect("blocked row in a layer with no blocked slot");
            self.elided.for_each_row(row - nm, |off, code| {
                f(off, Compact::new(unelide(code, p), true))
            });
        }
    }

    /// The `g`-code of a row over `slots`, packed low bit first.
    ///
    /// `g(.) = 0`, `g(`(`) = g(`)`) = 1` (TR §4.4). Every state in a row shares
    /// its left subcode, so this is a property of the row; `slots` must all lie
    /// inside that left half. For a blocked row the code is stored with the
    /// blocked slot elided, so the read is shifted — and the blocked slot itself
    /// holds `.` by construction, hence `g = 0`.
    pub fn row_key(&self, row: usize, slots: &[usize]) -> u32 {
        let nm = self.main.num_rows();
        let (l, p) = if row < nm {
            (self.main.row_left(row), None)
        } else {
            (self.elided.row_left(row - nm), self.bp)
        };
        let mut key = 0u32;
        for (b, &j) in slots.iter().enumerate() {
            let bit = match p {
                Some(p) if j == p => 0,
                Some(p) if j > p => u32::from(sym(l, j - 1) != crate::state2::DOT),
                _ => u32::from(sym(l, j) != crate::state2::DOT),
            };
            key |= bit << b;
        }
        key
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

    /// The property the parallel sweep rests on: rows are contiguous runs of
    /// ranks that tile the whole count array in row order, and `locate` splits
    /// `rank` into (row, offset within row).
    #[test]
    fn rows_tile_the_rank_space() {
        for width in 2..=14usize {
            for h0 in 1..=2usize {
                let main = HalfTables::new(width, h0);
                let elided = HalfTables::new(width - 1, h0);
                for bp in [None, Some(0), Some(width / 2), Some(width - 1)] {
                    let ix = Indexer::new(&main, &elided, bp);
                    let mut cursor = 0u64;
                    for row in 0..ix.num_rows() {
                        assert_eq!(ix.row_start(row), cursor, "row {row} is not contiguous");
                        let len = ix.row_len(row);
                        assert!(len > 0, "empty row {row}");
                        let mut seen = 0u64;
                        ix.for_each_row(row, |off, st| {
                            assert!(off < len);
                            assert_eq!(ix.rank(st), cursor + off);
                            assert_eq!(ix.locate(st), (row, off));
                            seen += 1;
                        });
                        assert_eq!(seen, len);
                        cursor += len;
                    }
                    assert_eq!(cursor, ix.size(), "rows do not cover the rank space");
                }
            }
        }
    }

    /// `row_key` must read the same `g` bits whether a state sits in the main
    /// block or, one slot narrower, in the blocked block.
    ///
    /// The slot list deliberately *includes* `bp` whenever it falls inside the
    /// prefix, so the `j == p` case is covered too: a blocked state holds `.`
    /// there, so the honest answer is `g = 0`, and reading it off the state is
    /// the same check as everywhere else. A `Down` layer at column `c < n - 1`
    /// carries `bp = c + 1`, which is *not* one of the columns the layer
    /// excludes, so that case is live in production and not just in theory.
    #[test]
    fn row_key_reads_through_the_blocked_elision() {
        for width in 4..=12usize {
            let main = HalfTables::new(width, 1);
            let elided = HalfTables::new(width - 1, 1);
            let m = width / 2;
            for bp in 0..width {
                let ix = Indexer::new(&main, &elided, Some(bp));
                let slots: Vec<usize> = (0..(width - 1) / 2).collect();
                ix.for_each(|_, st| {
                    let (row, _) = ix.locate(st);
                    let mut want = 0u32;
                    for (b, &j) in slots.iter().enumerate() {
                        want |= u32::from(sym(st.code, j) != crate::state2::DOT) << b;
                    }
                    assert_eq!(
                        ix.row_key(row, &slots),
                        want,
                        "width {width}, bp {bp}, m {m}, state {}",
                        st.render(width, Some(bp))
                    );
                });
            }
        }
    }

    /// SplitMix64. Deterministic on purpose: a sampled failure has to be
    /// reproducible from the seed printed in the assertion message.
    fn splitmix(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Exhaustive enumeration is hopeless past ~width 18 (`4^9` codes is
    /// already the *table*, and the state space is `M_{w+1} - M_{w-1}`), so the
    /// wide widths are checked by sampling: `rank(unrank(i)) == i` on random
    /// `i`, plus the indices random draws never hit — `0`, `count - 1`, the
    /// main/blocked seam and every start-height block boundary.
    ///
    /// The count itself is checked exactly, against the Motzkin closed form.
    fn sampled_roundtrip(width: usize, samples: usize) {
        let main = HalfTables::new(width, 1);
        let elided = HalfTables::new(width - 1, 1);
        assert_eq!(
            u128::from(main.total()),
            crate::motzkin::motzkin(width + 1) - crate::motzkin::motzkin(width),
            "main states, width {width}"
        );
        let bp = width / 2;
        let ix = Indexer::new(&main, &elided, Some(bp));
        let total = ix.size();
        assert_eq!(
            u128::from(total),
            crate::motzkin::motzkin(width + 1) - crate::motzkin::motzkin(width - 1),
            "layer space, width {width}"
        );

        let mut probes: Vec<u64> = vec![0, 1, total - 2, total - 1];
        // The seam between the main block and the blocked block, either side.
        probes.push(main.total() - 1);
        probes.push(main.total());
        // Every start-height block boundary of both halves of the index.
        for (off, t) in [(0u64, &main), (main.total(), &elided)] {
            for &b in t.block_starts() {
                if b < t.total() {
                    probes.push(off + b);
                }
                if b > 0 {
                    probes.push(off + b - 1);
                }
            }
        }
        let mut seed = 0x5eed_0000_0000_0000 ^ width as u64;
        for _ in 0..samples {
            probes.push(splitmix(&mut seed) % total);
        }

        for &i in &probes {
            let st = ix.unrank(i);
            assert!(
                is_valid(st.code, width, 1),
                "width {width}: unrank({i}) is not a valid code"
            );
            if st.blocked {
                assert_eq!(
                    sym(st.code, bp),
                    crate::state2::DOT,
                    "width {width}: blocked state {i} does not hold `.` at bp"
                );
            }
            assert_eq!(ix.rank(st), i, "width {width}: rank(unrank({i})) != {i}");
            let (row, off) = ix.locate(st);
            assert_eq!(
                ix.row_start(row) + off,
                i,
                "width {width}: locate disagrees with rank at {i}"
            );
            assert!(off < ix.row_len(row), "width {width}: offset past its row");
        }
    }

    /// Width 24 is the widest that builds in seconds and a few hundred MB;
    /// 26 and 28 are the same check at record scale, behind `--ignored`.
    #[test]
    fn rank_roundtrips_on_samples_at_width_24() {
        sampled_roundtrip(24, 20_000);
    }

    #[test]
    #[ignore = "heavy: width 28 allocates 4.3 GB of tables (~1.1 GB resident)"]
    fn rank_roundtrips_on_samples_at_widths_26_and_28() {
        sampled_roundtrip(26, 20_000);
        sampled_roundtrip(28, 20_000);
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

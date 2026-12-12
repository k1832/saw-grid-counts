//! Chunk index for the out-of-core M2 engine: a minimal perfect hash of the
//! frontier codes that is *sorted by `g`-pattern first*.
//!
//! [`crate::rank`] hashes a code by its half-split rank, which orders states by
//! `(start height, left subcode, right subcode)`. That order is what the
//! in-RAM sweep wants, and it is exactly the wrong one for the M2 schedule of
//! `notes/m2-design-sketch.md` §3b: there the disk file must be sorted by
//! `(prefix key, suffix key, index)`, so that a phase's RAM-resident unit is a
//! small set of long runs rather than a scatter.
//!
//! The observation that makes the sorted order cheap is that a code factors
//! into *where* its non-`.` slots are and *what* they say:
//!
//! - the `g`-pattern `G` (bit `i` set iff slot `i` is not `.`) is the chunk key,
//!   and `(P, S) = (G mod 2^j, G div 2^j)` are the design's two bucket keys;
//! - given `G` with `k = popcount(G)`, the valid codes with that pattern are in
//!   bijection with the ±1 words of length `k` from `h0` to `0` that never dip
//!   below zero — a set whose size `D[k]` does not depend on *where* the `k`
//!   slots sit.
//!
//! So a chunk holds `D[k]` states (twice that when the layer's blocked block
//! contributes), every chunk length is a table lookup, and the whole file
//! layout is a closed form rather than a stored directory.
//!
//! Within a chunk the word is ranked by the same half-split trick as
//! [`crate::rank`], on the *slot* split `m = n / 2`:
//!
//! ```text
//! index(code) = base[kl][kr][h] + lidx(l) * f[kr][h] + ridx(r)
//! ```
//!
//! with `h` the height after the left half, `lidx` the index of the left word
//! among the words of length `kl` from `h0` to `h`, and `ridx` likewise for the
//! right. Both are read off a table indexed by the raw half subcode, so the hot
//! path is two wide-table loads and a multiply-add, as in `rank.rs`.

use rayon::prelude::*;

use crate::state2::{CLOSE, DOT, OPEN, sym};

/// Slot count beyond which the half tables stop being affordable, matching
/// [`crate::rank::MAX_TABLE_WIDTH`].
pub const MAX_N: usize = 28;

/// `u64` packing of one half-table entry: height in bits 0..8, `g`-pattern of
/// the half in bits 8..24, index within the (pattern, height) class in 24..48.
const INVALID: u64 = u64::MAX;

#[inline]
fn pack(h: usize, g: u32, idx: u64) -> u64 {
    debug_assert!(h < 0xff && g < (1 << 16) && idx < (1 << 24));
    (h as u64) | ((g as u64) << 8) | (idx << 24)
}

#[inline]
fn ent_h(e: u64) -> usize {
    (e & 0xff) as usize
}

#[inline]
fn ent_g(e: u64) -> u32 {
    ((e >> 8) & 0xffff) as u32
}

#[inline]
fn ent_idx(e: u64) -> u64 {
    e >> 24
}

/// Tables shared by every layer of a run: the ballot-path counts, the two
/// half-subcode lookup tables, and the word lists the enumeration replays.
pub struct ChunkTables {
    /// Frontier width in slots (`n = N + 1`).
    pub n: usize,
    /// Terminal-linked fragments at the start of a code.
    pub h0: usize,
    /// Slots in the left half.
    pub m: usize,
    /// Slots in the right half.
    pub rw: usize,
    hmax: usize,
    /// `paths[len][from][to]`: ±1 words of length `len` from `from` to `to`
    /// that never go below zero.
    paths: Vec<u64>,
    /// `dtot[k]`: states in a chunk whose pattern has `k` set bits.
    dtot: Vec<u64>,
    /// `e[kl][h]`: left words of length `kl` from `h0` to `h`.
    e: Vec<u64>,
    /// `f[kr][h]`: right words of length `kr` from `h` to `0`.
    f: Vec<u64>,
    /// `basek[kl][kr][h] = sum_{h' < h} e[kl][h'] * f[kr][h']`.
    basek: Vec<u64>,
    /// `hspan[kl][kr] = (first h, last h)`, both of the shared parity; empty
    /// when the two halves cannot meet.
    hspan: Vec<(u8, u8)>,
    lt: Vec<u64>,
    rt: Vec<u64>,
    wordsl: Vec<Vec<u32>>,
    wordsr: Vec<Vec<u32>>,
}

impl ChunkTables {
    pub fn new(n: usize, h0: usize) -> Self {
        assert!((2..=MAX_N).contains(&n), "frontier width {n} out of range");
        let m = n / 2;
        let rw = n - m;
        assert!(m <= 16 && rw <= 16, "half pattern wider than the u16 field");
        // A path from `from` to `to` in `len` steps peaks no higher than
        // `(from + to + len) / 2`, and every argument here is at most `n`.
        let hmax = 2 * n + 2;
        let hs = hmax + 1;

        let mut paths = vec![0u64; (n + 1) * hs * hs];
        for h in 0..hs {
            paths[h * hs + h] = 1; // len 0
        }
        for len in 1..=n {
            for from in 0..hs {
                for to in 0..hs {
                    let up = if from + 1 < hs {
                        paths[(len - 1) * hs * hs + (from + 1) * hs + to]
                    } else {
                        0
                    };
                    let down = if from >= 1 {
                        paths[(len - 1) * hs * hs + (from - 1) * hs + to]
                    } else {
                        0
                    };
                    paths[len * hs * hs + from * hs + to] = up + down;
                }
            }
        }
        let at = |len: usize, from: usize, to: usize| paths[len * hs * hs + from * hs + to];

        let dtot: Vec<u64> = (0..=n).map(|k| at(k, h0, 0)).collect();
        let e: Vec<u64> = (0..=m)
            .flat_map(|k| (0..hs).map(move |h| (k, h)))
            .map(|(k, h)| at(k, h0, h))
            .collect();
        let f: Vec<u64> = (0..=rw)
            .flat_map(|k| (0..hs).map(move |h| (k, h)))
            .map(|(k, h)| at(k, h, 0))
            .collect();

        let mut basek = vec![0u64; (m + 1) * (rw + 1) * hs];
        let mut hspan = vec![(1u8, 0u8); (m + 1) * (rw + 1)];
        for kl in 0..=m {
            for kr in 0..=rw {
                let mut acc = 0u64;
                let (mut lo, mut hi) = (usize::MAX, 0usize);
                for h in 0..hs {
                    basek[(kl * (rw + 1) + kr) * hs + h] = acc;
                    let both = e[kl * hs + h] * f[kr * hs + h];
                    if both > 0 {
                        lo = lo.min(h);
                        hi = hi.max(h);
                    }
                    acc += both;
                }
                if lo != usize::MAX {
                    hspan[kl * (rw + 1) + kr] = (lo as u8, hi as u8);
                }
                debug_assert_eq!(acc, dtot[kl + kr], "chunk size splits by height");
            }
        }

        let words = |k: usize, from: usize, to: usize| -> Vec<u32> {
            (0..at(k, from, to))
                .map(|i| unrank_word(i, k, from, to, &paths, hs))
                .collect()
        };
        let wordsl: Vec<Vec<u32>> = (0..=m)
            .flat_map(|k| (0..hs).map(move |h| (k, h)))
            .map(|(k, h)| words(k, h0, h))
            .collect();
        let wordsr: Vec<Vec<u32>> = (0..=rw)
            .flat_map(|k| (0..hs).map(move |h| (k, h)))
            .map(|(k, h)| words(k, h, 0))
            .collect();

        let mut lt = vec![INVALID; 1usize << (2 * m)];
        let mut rt = vec![INVALID; 1usize << (2 * rw)];
        let block = 1usize << 14;
        lt.par_chunks_mut(block).enumerate().for_each(|(bi, blk)| {
            for (i, slot) in blk.iter_mut().enumerate() {
                *slot = left_entry(((bi * block) + i) as u64, m, h0, &paths, hs);
            }
        });
        rt.par_chunks_mut(block).enumerate().for_each(|(bi, blk)| {
            for (i, slot) in blk.iter_mut().enumerate() {
                *slot = right_entry(((bi * block) + i) as u64, rw, &paths, hs);
            }
        });

        ChunkTables {
            n,
            h0,
            m,
            rw,
            hmax,
            paths,
            dtot,
            e,
            f,
            basek,
            hspan,
            lt,
            rt,
            wordsl,
            wordsr,
        }
    }

    /// Bytes of heap the two wide half tables own — the run's fixed overhead
    /// before any array slot is allocated.
    pub fn heap_bytes(&self) -> usize {
        8 * (self.lt.capacity() + self.rt.capacity() + self.paths.capacity())
    }

    /// States in a chunk whose pattern has `k` set bits, blocked block aside.
    #[inline]
    pub fn chunk_states(&self, k: usize) -> u64 {
        self.dtot[k]
    }

    /// Valid codes of width `n`, i.e. the size of the main block.
    pub fn total_main(&self) -> u64 {
        (0..1u64 << self.n)
            .map(|g| self.dtot[(g as u32).count_ones() as usize])
            .sum()
    }

    /// `(g`-pattern, index within the chunk's main block`)` of a valid code.
    ///
    /// Validity is a precondition (as it is for [`crate::rank::HalfTables::rank`]);
    /// every caller feeds a successor of [`crate::engine2::expand2`].
    #[inline]
    pub fn locate(&self, code: u64) -> (u32, u64) {
        let l = (code & ((1u64 << (2 * self.m)) - 1)) as usize;
        let r = (code >> (2 * self.m)) as usize;
        let le = self.lt[l];
        let re = self.rt[r];
        debug_assert!(le != INVALID && re != INVALID, "index of an invalid code");
        let h = ent_h(le);
        debug_assert_eq!(h, ent_h(re), "halves disagree on the joining height");
        let gl = ent_g(le);
        let gr = ent_g(re);
        let kl = gl.count_ones() as usize;
        let kr = gr.count_ones() as usize;
        let hs = self.hmax + 1;
        let idx = self.basek[(kl * (self.rw + 1) + kr) * hs + h]
            + ent_idx(le) * self.f[kr * hs + h]
            + ent_idx(re);
        (gl | (gr << self.m), idx)
    }

    /// Visits `(code, index)` for every state of the chunk `g`, in index order.
    ///
    /// `lbuf` / `rbuf` are caller-owned scratch so the hot loop allocates
    /// nothing. The blocked block is *not* included: it repeats these codes at
    /// an offset of `chunk_states(k)`, which the caller adds.
    pub fn for_each_in_chunk(
        &self,
        g: u32,
        lbuf: &mut Vec<u64>,
        rbuf: &mut Vec<u64>,
        mut visit: impl FnMut(u64, u64),
    ) {
        let gl = g & ((1u32 << self.m) - 1);
        let gr = g >> self.m;
        let kl = gl.count_ones() as usize;
        let kr = gr.count_ones() as usize;
        let hs = self.hmax + 1;
        let (lo, hi) = self.hspan[kl * (self.rw + 1) + kr];
        if lo > hi {
            return;
        }
        let mut idx = self.basek[(kl * (self.rw + 1) + kr) * hs + lo as usize];
        for h in (lo as usize..=hi as usize).step_by(2) {
            let ecnt = self.e[kl * hs + h];
            let fcnt = self.f[kr * hs + h];
            if ecnt == 0 || fcnt == 0 {
                continue;
            }
            debug_assert_eq!(idx, self.basek[(kl * (self.rw + 1) + kr) * hs + h]);
            splat_all(&self.wordsl[kl * hs + h], gl, 0, lbuf);
            splat_all(&self.wordsr[kr * hs + h], gr, self.m, rbuf);
            for &lc in lbuf.iter() {
                for &rc in rbuf.iter() {
                    visit(lc | rc, idx);
                    idx += 1;
                }
            }
        }
    }
}

/// Words in the order [`rank_word`] counts, chosen so that a step down sorts
/// before a step up: `idx` selects one of `paths[k][from][to]`.
fn unrank_word(mut idx: u64, k: usize, from: usize, to: usize, paths: &[u64], hs: usize) -> u32 {
    let mut h = from;
    let mut w = 0u32;
    for p in 0..k {
        let rem = k - p - 1;
        let down = if h >= 1 {
            paths[rem * hs * hs + (h - 1) * hs + to]
        } else {
            0
        };
        if idx < down {
            h -= 1;
        } else {
            idx -= down;
            w |= 1 << p;
            h += 1;
        }
    }
    debug_assert_eq!(h, to);
    debug_assert_eq!(idx, 0);
    w
}

/// Index of `w` among the words of length `k` from `from` to `to`.
fn rank_word(w: u32, k: usize, from: usize, to: usize, paths: &[u64], hs: usize) -> u64 {
    let mut h = from;
    let mut r = 0u64;
    for p in 0..k {
        let rem = k - p - 1;
        if (w >> p) & 1 == 1 {
            if h >= 1 {
                r += paths[rem * hs * hs + (h - 1) * hs + to];
            }
            h += 1;
        } else {
            h -= 1;
        }
    }
    r
}

/// Writes each word of `words` into the slots `g` marks, offset by `shift`
/// slots, as a packed 2-bit-per-slot code.
fn splat_all(words: &[u32], g: u32, shift: usize, out: &mut Vec<u64>) {
    out.clear();
    out.reserve(words.len());
    let mut pos: [usize; 32] = [0; 32];
    let mut k = 0usize;
    let mut bits = g;
    while bits != 0 {
        let i = bits.trailing_zeros() as usize;
        pos[k] = 2 * (i + shift);
        k += 1;
        bits &= bits - 1;
    }
    for &w in words {
        let mut code = 0u64;
        for (q, &sh) in pos[..k].iter().enumerate() {
            let s = if (w >> q) & 1 == 1 { OPEN } else { CLOSE };
            code |= u64::from(s) << sh;
        }
        out.push(code);
    }
}

/// Table entry for a left subcode: valid prefixes only, keyed by the height
/// they reach from `h0`.
fn left_entry(code: u64, m: usize, h0: usize, paths: &[u64], hs: usize) -> u64 {
    let mut h = h0 as i64;
    let mut g = 0u32;
    let mut w = 0u32;
    let mut k = 0usize;
    for i in 0..m {
        match sym(code, i) {
            DOT => {}
            OPEN => {
                g |= 1 << i;
                w |= 1 << k;
                k += 1;
                h += 1;
            }
            CLOSE => {
                g |= 1 << i;
                k += 1;
                h -= 1;
                if h < 0 {
                    return INVALID;
                }
            }
            _ => return INVALID,
        }
    }
    let h = h as usize;
    if h >= hs {
        return INVALID;
    }
    pack(h, g, rank_word(w, k, h0, h, paths, hs))
}

/// Table entry for a right subcode: the start height is forced by the net
/// drop, and the word must never dip below zero on the way to `0`.
fn right_entry(code: u64, rw: usize, paths: &[u64], hs: usize) -> u64 {
    let mut net = 0i64;
    for i in 0..rw {
        match sym(code, i) {
            DOT => {}
            OPEN => net -= 1,
            CLOSE => net += 1,
            _ => return INVALID,
        }
    }
    if net < 0 || net as usize >= hs {
        return INVALID;
    }
    let start = net as usize;
    let mut h = start as i64;
    let mut g = 0u32;
    let mut w = 0u32;
    let mut k = 0usize;
    for i in 0..rw {
        match sym(code, i) {
            DOT => {}
            OPEN => {
                g |= 1 << i;
                w |= 1 << k;
                k += 1;
                h += 1;
            }
            _ => {
                g |= 1 << i;
                k += 1;
                h -= 1;
                if h < 0 {
                    return INVALID;
                }
            }
        }
    }
    debug_assert_eq!(h, 0);
    pack(start, g, rank_word(w, k, start, 0, paths, hs))
}

// ---------------------------------------------------------------------------
// File layout
// ---------------------------------------------------------------------------

/// Where every chunk of one *layer family* sits in the file.
///
/// The file is sorted by `(P, S, index)`: prefix bucket `P` is one contiguous
/// run, and inside it the `2^(n-j)` suffix chunks follow in `S` order. Nothing
/// is stored per chunk — a chunk's length is `D[popcount(G)]`, doubled when the
/// layer has a blocked-candidate slot that this pattern leaves free — so the
/// whole directory is two small prefix-sum tables.
#[derive(Debug)]
pub struct Layout {
    pub n: usize,
    pub j: usize,
    pub bp: Option<usize>,
    /// `1 << (n - j)`, the number of suffix keys.
    pub dim: usize,
    /// `1 << j`, the number of prefix buckets.
    pub np: usize,
    /// `cum[a * (dim + 1) + s]`: slots before suffix key `s` inside a bucket
    /// whose prefix key has `a` set bits, with the suffix-side blocked factor
    /// folded in.
    cum: Vec<u64>,
    /// First slot of each prefix bucket, with a final sentinel.
    base: Vec<u64>,
    pub total: u64,
}

impl Layout {
    pub fn new(tabs: &ChunkTables, j: usize, bp: Option<usize>) -> Self {
        let n = tabs.n;
        assert!(j >= 1 && j < n, "split column {j} outside 1 .. {n}");
        if let Some(p) = bp {
            assert!(p < n, "blocked slot {p} outside the frontier");
        }
        let dim = 1usize << (n - j);
        let np = 1usize << j;
        let suffix_free = |s: usize| match bp {
            Some(p) if p >= j => (s >> (p - j)) & 1 == 0,
            _ => false,
        };
        let mut cum = vec![0u64; (j + 1) * (dim + 1)];
        for a in 0..=j {
            let row = a * (dim + 1);
            let mut acc = 0u64;
            for s in 0..dim {
                cum[row + s] = acc;
                let k = a + (s as u32).count_ones() as usize;
                acc += tabs.dtot[k] * if suffix_free(s) { 2 } else { 1 };
            }
            cum[row + dim] = acc;
        }
        let mut base = vec![0u64; np + 1];
        let mut acc = 0u64;
        for (p, slot) in base.iter_mut().enumerate().take(np) {
            *slot = acc;
            let a = (p as u32).count_ones() as usize;
            acc += mult_p(bp, j, p) * cum[a * (dim + 1) + dim];
        }
        base[np] = acc;
        Layout {
            n,
            j,
            bp,
            dim,
            np,
            cum,
            base,
            total: acc,
        }
    }

    /// The blocked block doubles a chunk exactly when the layer's marker slot
    /// sits in the prefix and this bucket leaves it free.
    #[inline]
    fn mp(&self, p: usize) -> u64 {
        mult_p(self.bp, self.j, p)
    }

    /// First slot of prefix bucket `p`.
    #[inline]
    pub fn bucket_start(&self, p: usize) -> u64 {
        self.base[p]
    }

    #[inline]
    pub fn bucket_len(&self, p: usize) -> u64 {
        self.base[p + 1] - self.base[p]
    }

    /// Slots held by suffix keys `s0 .. s1` of bucket `p`.
    #[inline]
    pub fn span_len(&self, p: usize, s0: usize, s1: usize) -> u64 {
        let a = (p as u32).count_ones() as usize;
        let row = a * (self.dim + 1);
        self.mp(p) * (self.cum[row + s1] - self.cum[row + s0])
    }

    /// File offset of chunk `(p, s)`.
    #[inline]
    pub fn chunk_start(&self, p: usize, s: usize) -> u64 {
        let a = (p as u32).count_ones() as usize;
        self.base[p] + self.mp(p) * self.cum[a * (self.dim + 1) + s]
    }

    /// Slots in chunk `(p, s)`, blocked block included.
    #[inline]
    pub fn chunk_len(&self, tabs: &ChunkTables, p: usize, s: usize) -> u64 {
        let k = (p as u32).count_ones() as usize + (s as u32).count_ones() as usize;
        let mult = match self.bp {
            None => 1,
            Some(bp) if bp < self.j => self.mp(p),
            Some(bp) => {
                if (s >> (bp - self.j)) & 1 == 0 {
                    2
                } else {
                    1
                }
            }
        };
        tabs.dtot[k] * mult
    }

    /// Slots of a whole `(prefix range, suffix range)` unit, i.e. what the RAM
    /// budget has to cover.
    pub fn unit_slots(&self, p0: usize, p1: usize, s0: usize, s1: usize) -> u64 {
        (p0..p1).map(|p| self.span_len(p, s0, s1)).sum()
    }

    /// `weights[a]` = total blocked-block multiplier of the prefix buckets with
    /// `a` set bits.
    ///
    /// A suffix window's slot count is `sum_a weights[a] * (cum[a][s1] -
    /// cum[a][s0])`, so sizing a phase-A unit costs `O(j)` per candidate window
    /// instead of `O(2^j)`.
    pub fn prefix_weights(&self) -> Vec<u64> {
        let mut w = vec![0u64; self.j + 1];
        for p in 0..self.np {
            w[(p as u32).count_ones() as usize] += self.mp(p);
        }
        w
    }

    /// Slots held by suffix keys `s0 .. s1` across every prefix bucket.
    pub fn window_slots(&self, weights: &[u64], s0: usize, s1: usize) -> u64 {
        (0..=self.j)
            .map(|a| {
                let row = a * (self.dim + 1);
                weights[a] * (self.cum[row + s1] - self.cum[row + s0])
            })
            .sum()
    }
}

#[inline]
fn mult_p(bp: Option<usize>, j: usize, p: usize) -> u64 {
    match bp {
        Some(b) if b < j => {
            if (p >> b) & 1 == 0 {
                2
            } else {
                1
            }
        }
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rank::{HalfTables, Indexer};
    use crate::state2::Compact;
    use std::collections::BTreeSet;

    /// The chunk index is a minimal perfect hash of the same state space the
    /// rank tables hash — a different order over the identical set.
    #[test]
    fn chunk_index_is_a_minimal_perfect_hash() {
        for n in 3..=12usize {
            let tabs = ChunkTables::new(n, 1);
            let main = HalfTables::new(n, 1);
            assert_eq!(tabs.total_main(), main.total(), "n {n}");

            let mut seen = vec![false; main.total() as usize];
            let mut offs = vec![0u64; (1usize << n) + 1];
            let mut acc = 0u64;
            for (g, slot) in offs.iter_mut().enumerate().take(1usize << n) {
                *slot = acc;
                acc += tabs.chunk_states((g as u32).count_ones() as usize);
            }
            offs[1 << n] = acc;
            assert_eq!(acc, main.total());

            let mut lbuf = Vec::new();
            let mut rbuf = Vec::new();
            for (g, &base) in offs.iter().enumerate().take(1usize << n) {
                let mut count = 0u64;
                tabs.for_each_in_chunk(g as u32, &mut lbuf, &mut rbuf, |code, idx| {
                    assert!(crate::state2::is_valid(code, n, 1), "invalid code in chunk");
                    assert_eq!(tabs.locate(code), (g as u32, idx), "locate disagrees");
                    let slot = (base + idx) as usize;
                    assert!(!seen[slot], "index collision");
                    seen[slot] = true;
                    count += 1;
                });
                assert_eq!(count, tabs.chunk_states((g as u32).count_ones() as usize));
            }
            assert!(seen.iter().all(|&b| b), "index is not onto");
        }
    }

    /// Enumeration and the rank tables agree on the state *set* at every layer
    /// family, blocked block included.
    #[test]
    fn layout_matches_the_rank_family_sizes() {
        for n in 3..=10usize {
            let tabs = ChunkTables::new(n, 1);
            let main = HalfTables::new(n, 1);
            let elided = HalfTables::new(n - 1, 1);
            for j in 1..n {
                for bp in [None, Some(0), Some(j - 1), Some(j), Some(n - 1)] {
                    let lay = Layout::new(&tabs, j, bp);
                    let ix = Indexer::new(&main, &elided, bp);
                    assert_eq!(lay.total, ix.size(), "n {n}, j {j}, bp {bp:?}");

                    // Chunks tile the file, and the enumeration of every chunk
                    // recovers exactly the family's states.
                    let mut want = BTreeSet::new();
                    ix.for_each(|_, st| {
                        want.insert(st);
                    });
                    let mut got = BTreeSet::new();
                    let (mut lbuf, mut rbuf) = (Vec::new(), Vec::new());
                    let mut cursor = 0u64;
                    for p in 0..lay.np {
                        assert_eq!(lay.bucket_start(p), cursor);
                        for s in 0..lay.dim {
                            let g = (p | (s << j)) as u32;
                            let k = g.count_ones() as usize;
                            let start = lay.chunk_start(p, s);
                            assert_eq!(start, cursor, "chunk ({p}, {s}) is not contiguous");
                            let len = lay.chunk_len(&tabs, p, s);
                            let blocked = bp.is_some_and(|b| (g >> b) & 1 == 0);
                            assert_eq!(len, tabs.chunk_states(k) * if blocked { 2 } else { 1 });
                            tabs.for_each_in_chunk(g, &mut lbuf, &mut rbuf, |code, idx| {
                                assert!(idx < len);
                                got.insert(Compact::new(code, false));
                                if blocked {
                                    got.insert(Compact::new(code, true));
                                }
                            });
                            cursor += len;
                        }
                    }
                    assert_eq!(cursor, lay.total, "chunks do not tile the file");
                    assert_eq!(got, want, "n {n}, j {j}, bp {bp:?}");
                }
            }
        }
    }
}

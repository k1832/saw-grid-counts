//! Milestone M2: the out-of-core frontier sweep.
//!
//! The count array lives in a file and only one *unit* — a slice of the
//! `(P, S)` chunk grid — is resident at a time. The schedule is the one
//! `notes/m2-design-sketch.md` §3b proposes and `src/m2proto.rs` validated in
//! RAM: each grid row is cut into
//!
//! - **phase A**, layers `Right(0,1) .. Down(j-1)`, run over units that are
//!   *ranges of suffix keys* aligned to the pairs `{2t, 2t+1}` the straddling
//!   `Right(j-1, j)` can move between, and
//! - **phase B**, layers `Right(j, j+1) .. Down(n-1)`, run over units that are
//!   ranges of prefix keys.
//!
//! Both unit shapes are closed under their phase, so a unit is loaded, taken
//! through the whole phase in RAM, and written back once. There is no shuffle
//! pass and no cross-unit accumulation (review Q5).
//!
//! # Files
//!
//! Two files ping-pong, and their roles are fixed rather than alternating: a
//! row boundary always has the marker clear, and a phase boundary always has it
//! at slot `j`, so `arr0.bin` always holds the `bp = None` family and
//! `arr1.bin` the `bp = Some(j)` one. A phase reads one and writes the other,
//! which is also what makes a crash recoverable: the file being written is the
//! only one that can be torn, and the checkpoint still names the intact one.
//!
//! Peak disk is therefore both families at once: 1.74x `state_space(N)`, or
//! 2.35x the smaller of the two. At `N = 24` that is 156 GB at 4 bytes a slot
//! and 313 GB at 8. `a(28)` (`N = 27` cells) would be 3.6 TB at 4 bytes and
//! 7.3 TB packed, hence a second drive.
//!
//! # Serialisation
//!
//! Dense per-chunk slot arrays: a chunk holds every state of its `g`-pattern in
//! [`crate::chunkidx`] index order, with no key stored beside the weight, so a
//! span of the file is a plain `Vec<W>` once the little-endian words are
//! decoded. Positions are a closed form of `(n, j, bp)`; the chunk directory is
//! rebuilt from it on every write rather than stored.
//!
//! # Integrity instrumentation (M3 groundwork)
//!
//! - every byte written is counted, printed per phase and appended to
//!   `run.log`, as `CLAUDE.md` §8 requires;
//! - each prefix bucket is BLAKE3-hashed as it is written, the bucket hashes
//!   are chained in `P` order into a phase hash, and the phase hashes are
//!   chained into a run hash. The hash covers the array bytes only — never
//!   transition counts, which are prime-dependent;
//! - a checkpoint is written after every phase, and `--resume` re-validates it
//!   against the files on disk and continues.
//!
//! Because a bucket's bytes reach its hasher in canonical `(P, S)` order
//! whatever the unit granularity, the chain hash depends on the array contents
//! alone: two runs with different `--ram-cap` produce the same run hash.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;

use crate::chunkidx::{ChunkTables, Layout};
use crate::engine2::{Epilogue, Layer, Op2, Succ2, expand2, is_identity_layer, layer_plan};
use crate::m2proto::{phase_cut, row_spans};
use crate::state2::{CLOSE, Compact};
use crate::weight::{Mp32, Mp61, Packed2, Weight};

/// Bytes staged per positioned read or write.
const SLAB_BYTES: usize = 32 << 20;

/// A weight that can be stored in a fixed-width little-endian file slot.
///
/// The residue is written raw: the file is a residue array, not a portable
/// interchange format, and re-reducing 2.2e10 slots per pass would cost more
/// than the I/O it rides on. `read_le` therefore takes the arithmetic context
/// only to *check* that what came back off the disk is still reduced — a
/// release assert, because the alternative is an unreduced word flowing into a
/// wrapping add and corrupting the pass silently.
pub trait DiskWeight: Weight + Copy + Send + Sync {
    const BYTES: usize;
    /// Short name for the run log and the resume check.
    fn mode_tag(ctx: Self::Ctx) -> String;
    fn write_le(self, out: &mut [u8]);
    fn read_le(bytes: &[u8], ctx: Self::Ctx) -> Self;
}

impl DiskWeight for Mp32 {
    const BYTES: usize = 4;

    fn mode_tag(ctx: Self::Ctx) -> String {
        format!("mp32:{}", ctx.value())
    }

    #[inline]
    fn write_le(self, out: &mut [u8]) {
        out.copy_from_slice(&self.value().to_le_bytes());
    }

    #[inline]
    fn read_le(bytes: &[u8], ctx: Self::Ctx) -> Self {
        let v = u32::from_le_bytes(bytes.try_into().expect("4 bytes"));
        assert!(v < ctx.value(), "residue {v} off disk is not reduced");
        Mp32::from_reduced(v)
    }
}

impl DiskWeight for Packed2 {
    const BYTES: usize = 8;

    fn mode_tag(ctx: Self::Ctx) -> String {
        format!("packed2:{}:{}", ctx.p0.value(), ctx.p1.value())
    }

    #[inline]
    fn write_le(self, out: &mut [u8]) {
        out.copy_from_slice(&self.raw().to_le_bytes());
    }

    #[inline]
    fn read_le(bytes: &[u8], ctx: Self::Ctx) -> Self {
        let v = u64::from_le_bytes(bytes.try_into().expect("8 bytes"));
        assert!(
            (v & 0xffff_ffff) < u64::from(ctx.p0.value()) && (v >> 32) < u64::from(ctx.p1.value()),
            "packed lanes off disk are not reduced"
        );
        Packed2::from_raw(v)
    }
}

impl DiskWeight for Mp61 {
    const BYTES: usize = 8;

    fn mode_tag(_ctx: Self::Ctx) -> String {
        "mp61".to_string()
    }

    #[inline]
    fn write_le(self, out: &mut [u8]) {
        out.copy_from_slice(&self.value().to_le_bytes());
    }

    #[inline]
    fn read_le(bytes: &[u8], _ctx: Self::Ctx) -> Self {
        let v = u64::from_le_bytes(bytes.try_into().expect("8 bytes"));
        assert!(v < crate::weight::P61, "residue off disk is not reduced");
        Mp61::from_reduced(v)
    }
}

// ---------------------------------------------------------------------------
// Units
// ---------------------------------------------------------------------------

/// A RAM-resident rectangle of the `(P, S)` chunk grid.
///
/// Phase A units span every prefix key and an aligned range of suffix keys
/// (a whole number of straddler pairs); phase B units span a range of prefix
/// keys and every suffix key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    pub p0: usize,
    pub p1: usize,
    pub s0: usize,
    pub s1: usize,
}

impl Unit {
    #[inline]
    fn slen(&self) -> usize {
        self.s1 - self.s0
    }

    #[inline]
    fn nchunks(&self) -> usize {
        (self.p1 - self.p0) * self.slen()
    }

    /// Index of chunk `(p, s)` inside the unit.
    ///
    /// The bounds check is a *release* assert and is what stops a schedule bug
    /// from turning into a silently wrong answer: an out-of-unit successor
    /// would otherwise land on some other chunk's slot. Two compares on values
    /// already in registers — the closure claim of
    /// `notes/m2-bucketing-review2-gemini.md` Q3/Q5 is cheap enough to check on
    /// every transition of a record-scale run.
    #[inline]
    fn lc_of(&self, p: usize, s: usize) -> usize {
        let dp = p.wrapping_sub(self.p0);
        let ds = s.wrapping_sub(self.s0);
        assert!(
            dp < self.p1 - self.p0 && ds < self.slen(),
            "state with keys (P {p}, S {s}) is outside the loaded unit {self:?}"
        );
        dp * self.slen() + ds
    }
}

/// Chunk offsets inside a loaded unit, in `(P, S)` order — the same order the
/// file uses, so a prefix bucket's slice of the unit is one contiguous run at
/// both ends.
fn local_offsets(tabs: &ChunkTables, lay: &Layout, unit: Unit, out: &mut Vec<u64>) -> u64 {
    out.clear();
    out.reserve(unit.nchunks() + 1);
    let mut acc = 0u64;
    for p in unit.p0..unit.p1 {
        for s in unit.s0..unit.s1 {
            out.push(acc);
            acc += lay.chunk_len(tabs, p, s);
        }
    }
    out.push(acc);
    acc
}

// ---------------------------------------------------------------------------
// One layer over one loaded unit
// ---------------------------------------------------------------------------

/// Per-layer bookkeeping, reused across layers and units so the hot path never
/// reallocates.
#[derive(Default)]
struct LayerScratch {
    rep: Vec<u32>,
    gsize: Vec<u64>,
    reps: Vec<u32>,
    owner: Vec<u16>,
    pos: Vec<u32>,
}

/// Columns a layer's transitions may write, other than a `g`-invariant far-end
/// flip. Mirrors `m2proto::active`.
fn active(op: Op2) -> (usize, usize) {
    match op {
        Op2::Right { i } => (i, i + 1),
        Op2::Down { c, .. } | Op2::Leave { c } => (c, c),
    }
}

/// One layer over one loaded unit, `cur` to `next`.
///
/// **Why the parallel writes are disjoint.** A transition writes only the
/// layer's two active columns plus a far-end flip, and a flip is `g`-invariant
/// (`notes/m2-design-sketch.md` §2), so the output chunk agrees with the input
/// chunk on every `g` bit outside those two columns. Grouping the unit's chunks
/// by "pattern with the active bits cleared" therefore gives at most four
/// chunks per group and no transition ever leaves its group. Groups are handed
/// whole to tasks, each task owns its chunks' `&mut` slices, and the claim is
/// re-checked on every transition: unit membership by the release assert in
/// [`Unit::lc_of`], group ownership by a `debug_assert` on `owner`.
///
/// Determinism follows exactly as in [`crate::engine2`]: the slot sets are
/// disjoint at any task count and the per-task accumulators are folded in task
/// order, so the array is bit-identical however many threads run.
#[allow(clippy::too_many_arguments)]
fn run_layer<W: DiskWeight>(
    tabs: &ChunkTables,
    layer: &Layer,
    n: usize,
    j: usize,
    unit: Unit,
    off_in: &[u64],
    cur: &[W],
    off_out: &[u64],
    next: &mut [W],
    ctx: W::Ctx,
    ntasks: usize,
    scratch: &mut LayerScratch,
) -> (W, u64) {
    let nchunks = unit.nchunks();
    let pmask = (1usize << j) - 1;
    let (a, b) = active(layer.op);
    let mask = (1usize << a) | (1usize << b);

    // Group representatives: the chunk of the same pattern with both active
    // columns free. Clearing bits keeps `P` inside a phase-B unit (which fixes
    // no suffix bit) and keeps `S` inside a phase-A pair range (whose only free
    // suffix bit is `j`), so the representative is always resident.
    let rep = &mut scratch.rep;
    let gsize = &mut scratch.gsize;
    rep.clear();
    rep.resize(nchunks, 0);
    gsize.clear();
    gsize.resize(nchunks, 0);
    for p in unit.p0..unit.p1 {
        for s in unit.s0..unit.s1 {
            let lc = unit.lc_of(p, s);
            let len = off_out[lc + 1] - off_out[lc];
            let g = p | (s << j);
            let g2 = g & !mask;
            let (p2, s2) = (g2 & pmask, g2 >> j);
            assert!(
                p2 >= unit.p0 && p2 < unit.p1 && s2 >= unit.s0 && s2 < unit.s1,
                "layer {:?} would leave the loaded unit {unit:?}",
                layer.op
            );
            let r = unit.lc_of(p2, s2);
            rep[lc] = r as u32;
            gsize[r] += len;
        }
    }

    // Balance groups over tasks by cumulative output size, in `lc` order: no
    // sort, and the assignment is a function of the unit alone.
    let reps = &mut scratch.reps;
    reps.clear();
    let mut total = 0u64;
    for lc in 0..nchunks {
        if rep[lc] as usize == lc && gsize[lc] > 0 {
            reps.push(lc as u32);
            total += gsize[lc];
        }
    }
    let owner = &mut scratch.owner;
    owner.clear();
    owner.resize(nchunks, 0);
    let ntasks = ntasks.min(reps.len().max(1));
    let mut bounds: Vec<usize> = Vec::with_capacity(ntasks + 1);
    bounds.push(0);
    {
        let mut acc = 0u64;
        let mut cut = 1usize;
        for (i, &r) in reps.iter().enumerate() {
            acc += gsize[r as usize];
            while cut < ntasks && acc * ntasks as u64 >= total * cut as u64 {
                bounds.push(i + 1);
                cut += 1;
            }
        }
        while bounds.len() <= ntasks {
            bounds.push(reps.len());
        }
    }
    for (t, w) in bounds.windows(2).enumerate() {
        for &r in &reps[w[0]..w[1]] {
            let g = chunk_pattern(unit, r as usize, j);
            for sub in subsets(a, b) {
                let g2 = g | sub;
                let lc = unit.lc_of(g2 & pmask, g2 >> j);
                owner[lc] = t as u16;
            }
        }
    }

    // Disjoint `&mut` slices, peeled in `lc` order because the local offsets
    // are a prefix sum in that order.
    let pos = &mut scratch.pos;
    pos.clear();
    pos.resize(nchunks, u32::MAX);
    let mut pieces: Vec<Vec<&mut [W]>> = (0..ntasks).map(|_| Vec::new()).collect();
    let mut rest: &mut [W] = next;
    for lc in 0..nchunks {
        let len = (off_out[lc + 1] - off_out[lc]) as usize;
        if len == 0 {
            continue;
        }
        let (head, tail) = rest.split_at_mut(len);
        rest = tail;
        let t = owner[lc] as usize;
        pos[lc] = pieces[t].len() as u32;
        pieces[t].push(head);
    }
    assert!(rest.is_empty(), "chunks must tile the unit buffer");

    let rep_ro: &[u32] = rep;
    let pos_ro: &[u32] = pos;
    let owner_ro: &[u16] = owner;
    let reps_ro: &[u32] = reps;
    let results: Vec<(W, u64)> = pieces
        .into_par_iter()
        .enumerate()
        .map(|(task, mut owned)| {
            for piece in owned.iter_mut() {
                piece.fill(W::default());
            }
            let zero = W::default();
            let mut acc = W::default();
            let mut transitions = 0u64;
            let mut buf: Vec<Succ2> = Vec::with_capacity(2);
            let mut lbuf: Vec<u64> = Vec::new();
            let mut rbuf: Vec<u64> = Vec::new();
            let rng = &bounds[task..task + 2];
            for &r in &reps_ro[rng[0]..rng[1]] {
                let grep = chunk_pattern(unit, r as usize, j);
                for sub in subsets(a, b) {
                    let gfull = grep | sub;
                    let g = gfull as u32;
                    let lc = unit.lc_of(gfull & pmask_of(j), gfull >> j);
                    debug_assert_eq!(rep_ro[lc] as usize, r as usize);
                    debug_assert_eq!(owner_ro[lc] as usize, task);
                    let in_lo = off_in[lc];
                    let in_len = off_in[lc + 1] - in_lo;
                    if in_len == 0 {
                        continue;
                    }
                    let k = g.count_ones() as usize;
                    let dk = tabs.chunk_states(k);
                    let in_blocked = in_len > dk;
                    debug_assert!(in_len == dk || in_len == 2 * dk);
                    // Every successor that keeps its code lands in this very
                    // chunk at this very index — see `Stay`.
                    let stay = Stay {
                        piece: pos_ro[lc] as usize,
                        dk,
                        keep: gfull & !mask,
                        outside: !mask,
                    };
                    tabs.for_each_in_chunk(g, &mut lbuf, &mut rbuf, |code, idx| {
                        let base = (in_lo + idx) as usize;
                        let w0 = cur[base];
                        if w0 != zero {
                            expand(
                                tabs,
                                layer,
                                n,
                                j,
                                unit,
                                Compact::new(code, false),
                                idx,
                                stay,
                                &w0,
                                ctx,
                                &mut owned,
                                pos_ro,
                                owner_ro,
                                task,
                                &mut buf,
                                &mut acc,
                                &mut transitions,
                            );
                        }
                        if in_blocked {
                            let w1 = cur[base + dk as usize];
                            if w1 != zero {
                                expand(
                                    tabs,
                                    layer,
                                    n,
                                    j,
                                    unit,
                                    Compact::new(code, true),
                                    idx,
                                    stay,
                                    &w1,
                                    ctx,
                                    &mut owned,
                                    pos_ro,
                                    owner_ro,
                                    task,
                                    &mut buf,
                                    &mut acc,
                                    &mut transitions,
                                );
                            }
                        }
                    });
                }
            }
            (acc, transitions)
        })
        .collect();

    let mut acc = W::default();
    let mut transitions = 0u64;
    for (ta, tt) in &results {
        acc.add_assign(ta, ctx);
        transitions += tt;
    }
    (acc, transitions)
}

#[inline]
fn pmask_of(j: usize) -> usize {
    (1usize << j) - 1
}

/// The `g`-pattern of a chunk from its index inside a unit.
#[inline]
fn chunk_pattern(unit: Unit, lc: usize, j: usize) -> usize {
    let p = unit.p0 + lc / unit.slen();
    let s = unit.s0 + lc % unit.slen();
    p | (s << j)
}

/// The at most four bit patterns a layer's active columns can take.
#[inline]
fn subsets(a: usize, b: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (1usize << a, 1usize << b);
    let pairs: [usize; 4] = [0, x, y, x | y];
    let n = if a == b { 2 } else { 4 };
    pairs.into_iter().take(n)
}

/// What the layer's transitions may not change about the chunk they are in.
///
/// `piece` / `dk` serve the successors that *stay put*: under
/// [`Epilogue::Deferred`] every `Down` successor and the skip branch of every
/// `Right` keep the input's code — over two thirds of all transitions — and a
/// code determines its chunk and its index. Recognising them turns two wide
/// random table loads (`lt` and `rt` are 0.67 GB at the `a(25)` target) into one
/// 64-bit compare.
///
/// `keep` / `outside` serve the rest: `keep` is the input pattern masked to the
/// slots the layer cannot touch, and every successor must agree with it there.
/// That is the group-closure claim the parallel write-out rests on, checked in
/// release builds because it costs two `AND`s and a compare on values already in
/// registers — no load, unlike checking the `owner` table.
#[derive(Clone, Copy)]
struct Stay {
    piece: usize,
    dk: u64,
    keep: usize,
    outside: usize,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn expand<W: DiskWeight>(
    tabs: &ChunkTables,
    layer: &Layer,
    n: usize,
    j: usize,
    unit: Unit,
    st: Compact,
    st_idx: u64,
    stay: Stay,
    w: &W,
    ctx: W::Ctx,
    owned: &mut [&mut [W]],
    pos: &[u32],
    owner: &[u16],
    task: usize,
    buf: &mut Vec<Succ2>,
    acc: &mut W,
    transitions: &mut u64,
) {
    expand2(layer, n, st, buf);
    *transitions += buf.len() as u64;
    for s in buf.iter() {
        match s {
            Succ2::Complete => acc.add_assign(w, ctx),
            Succ2::To(ns) if ns.code == st.code => {
                let off = if ns.blocked { st_idx + stay.dk } else { st_idx };
                owned[stay.piece][off as usize].add_assign(w, ctx);
            }
            Succ2::To(ns) => {
                let (g, idx) = tabs.locate(ns.code);
                let g = g as usize;
                assert_eq!(
                    g & stay.outside,
                    stay.keep,
                    "a transition changed a `g` bit outside its layer's active columns"
                );
                let lc = unit.lc_of(g & pmask_of(j), g >> j);
                debug_assert_eq!(owner[lc] as usize, task, "a transition crossed its group");
                let off = if ns.blocked {
                    idx + tabs.chunk_states(g.count_ones() as usize)
                } else {
                    idx
                };
                owned[pos[lc] as usize][off as usize].add_assign(w, ctx);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Positioned I/O
// ---------------------------------------------------------------------------

fn read_span<W: DiskWeight>(
    f: &File,
    file_off: u64,
    dst: &mut [W],
    stage: &mut [u8],
    ctx: W::Ctx,
) -> u64 {
    let bw = W::BYTES;
    let per = stage.len() / bw;
    let mut done = 0usize;
    while done < dst.len() {
        let cnt = per.min(dst.len() - done);
        let bytes = &mut stage[..cnt * bw];
        f.read_exact_at(bytes, file_off + (done * bw) as u64)
            .expect("array read");
        dst[done..done + cnt]
            .par_chunks_mut(1 << 14)
            .zip(bytes.par_chunks((1 << 14) * bw))
            .for_each(|(d, s)| {
                for (dd, ss) in d.iter_mut().zip(s.chunks_exact(bw)) {
                    *dd = W::read_le(ss, ctx);
                }
            });
        done += cnt;
    }
    (dst.len() * bw) as u64
}

fn write_span<W: DiskWeight>(
    f: &File,
    file_off: u64,
    src: &[W],
    stage: &mut [u8],
    hasher: &mut blake3::Hasher,
) -> u64 {
    let bw = W::BYTES;
    let per = stage.len() / bw;
    let mut done = 0usize;
    while done < src.len() {
        let cnt = per.min(src.len() - done);
        let bytes = &mut stage[..cnt * bw];
        bytes
            .par_chunks_mut((1 << 14) * bw)
            .zip(src[done..done + cnt].par_chunks(1 << 14))
            .for_each(|(b, s)| {
                for (bb, ss) in b.chunks_exact_mut(bw).zip(s.iter()) {
                    ss.write_le(bb);
                }
            });
        hasher.update_rayon(bytes);
        f.write_all_at(bytes, file_off + (done * bw) as u64)
            .expect("array write");
        done += cnt;
    }
    (src.len() * bw) as u64
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct RunConfig {
    /// `N`, the grid side in cells.
    pub n_cells: usize,
    /// Split column; `0` picks `n / 2`.
    pub split: usize,
    pub dir: PathBuf,
    /// Bytes the two in-RAM unit buffers may occupy together.
    pub ram_cap: u64,
    /// Rayon workers; `0` means one per core.
    pub threads: usize,
    pub resume: bool,
    /// Stop cleanly after this many phases, for the resume test.
    pub stop_after: Option<usize>,
    /// Keep the array files after the run (needed to read the population back).
    pub keep: bool,
    pub quiet: bool,
}

impl RunConfig {
    pub fn new(n_cells: usize, dir: impl Into<PathBuf>) -> Self {
        RunConfig {
            n_cells,
            split: 0,
            dir: dir.into(),
            ram_cap: 8 << 30,
            threads: 0,
            resume: false,
            stop_after: None,
            keep: false,
            quiet: true,
        }
    }
}

pub struct RunOutcome<W> {
    /// `a(N)` in the run's arithmetic, or `None` when `stop_after` cut the run
    /// short.
    pub answer: Option<W>,
    pub chain: [u8; 32],
    pub phases_done: usize,
    pub bytes_read: u64,
    pub bytes_written: u64,
    /// Upper bound on bytes written by interrupted phases, which
    /// `bytes_written` cannot account for. Zero unless the run was resumed.
    pub unledgered_writes: u64,
    pub transitions: u64,
    pub secs: f64,
    pub split: usize,
    /// Slots in the largest unit actually loaded.
    pub max_unit_slots: u64,
    pub suffix_unit_keys: usize,
    pub prefix_unit_keys: usize,
}

fn hex(h: &[u8; 32]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

struct Checkpoint {
    /// Format version. 1 has no array digest, so a resume from one skips the
    /// content check; 2 and up must carry a well-formed `array=` line, and a
    /// malformed one is a hard error rather than a silent downgrade.
    version: u32,
    tag: String,
    n_cells: usize,
    split: usize,
    phases_done: usize,
    chain: [u8; 32],
    /// Hash of the array file the checkpoint names, i.e. the last completed
    /// phase's own hash. `--resume` re-derives it from the file before
    /// continuing, so a resume onto a corrupted array fails loudly.
    array: [u8; 32],
    bytes_read: u64,
    bytes_written: u64,
    transitions: u64,
    /// Upper bound on bytes written by phases that were interrupted and redone,
    /// which `bytes_written` (completed phases only) cannot see. Kept so the
    /// SSD-endurance total `CLAUDE.md` §8 asks for stays conservative.
    unledgered: u64,
}

impl Checkpoint {
    /// Writes to a temp file, fsyncs it, renames, then fsyncs the directory —
    /// so the checkpoint survives power loss, not only a `SIGKILL`.
    fn write(&self, path: &Path) {
        let body = format!(
            "version=2\ntag={}\nn_cells={}\nsplit={}\nphases_done={}\nchain={}\narray={}\n\
             bytes_read={}\nbytes_written={}\ntransitions={}\nunledgered_writes={}\n",
            self.tag,
            self.n_cells,
            self.split,
            self.phases_done,
            hex(&self.chain),
            hex(&self.array),
            self.bytes_read,
            self.bytes_written,
            self.transitions,
            self.unledgered
        );
        let tmp = path.with_extension("tmp");
        {
            let mut f = File::create(&tmp).expect("checkpoint write");
            f.write_all(body.as_bytes()).expect("checkpoint write");
            f.sync_all().expect("checkpoint sync");
        }
        std::fs::rename(&tmp, path).expect("checkpoint rename");
        if let Some(dir) = path.parent()
            && let Ok(d) = File::open(dir)
        {
            let _ = d.sync_all();
        }
    }

    fn read(path: &Path) -> Option<Self> {
        let body = std::fs::read_to_string(path).ok()?;
        let get = |key: &str| -> Option<String> {
            body.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(str::to_string)
        };
        let unhex = |h: &str| -> Option<[u8; 32]> {
            let mut out = [0u8; 32];
            for (i, b) in out.iter_mut().enumerate() {
                *b = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
            }
            Some(out)
        };
        let chain = unhex(&get("chain")?)?;
        let version: u32 = get("version")?.parse().ok()?;
        // Version 1 predates the array digest and resumes without the content
        // check; from version 2 a missing or malformed `array=` is an error, so
        // a damaged line cannot quietly disable the check.
        let array = if version >= 2 {
            unhex(&get("array")?)?
        } else {
            [0u8; 32]
        };
        Some(Checkpoint {
            version,
            tag: get("tag")?,
            n_cells: get("n_cells")?.parse().ok()?,
            split: get("split")?.parse().ok()?,
            phases_done: get("phases_done")?.parse().ok()?,
            chain,
            array,
            bytes_read: get("bytes_read")?.parse().ok()?,
            bytes_written: get("bytes_written")?.parse().ok()?,
            transitions: get("transitions")?.parse().ok()?,
            unledgered: get("unledgered_writes")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        })
    }
}

/// Chains per-bucket digests into the hash that commits to one array.
///
/// The granularity is the prefix bucket, not the `(P, S)` chunk: a bucket's
/// bytes reach its hasher in canonical `(P, S)` order however the run is chopped
/// into units, which is what makes the digest a function of the array alone.
fn chain_buckets(buckets: &[blake3::Hasher]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    for b in buckets {
        h.update(b.finalize().as_bytes());
    }
    *h.finalize().as_bytes()
}

/// Re-derives an array file's hash by reading it back, for `--resume`.
fn array_hash(f: &File, lay: &Layout, slot_bytes: usize, stage: &mut [u8]) -> [u8; 32] {
    let mut buckets: Vec<blake3::Hasher> = (0..lay.np).map(|_| blake3::Hasher::new()).collect();
    for (p, h) in buckets.iter_mut().enumerate() {
        let mut at = lay.bucket_start(p) * slot_bytes as u64;
        let end = at + lay.bucket_len(p) * slot_bytes as u64;
        while at < end {
            let len = stage.len().min((end - at) as usize);
            f.read_exact_at(&mut stage[..len], at).expect("array read");
            h.update_rayon(&stage[..len]);
            at += len as u64;
        }
    }
    chain_buckets(&buckets)
}

/// Largest aligned window of `width` suffix keys, in slots, over all prefix
/// buckets — what a phase-A unit costs at that granularity.
fn max_suffix_window(lay: &Layout, weights: &[u64], width: usize) -> u64 {
    (0..lay.dim / width)
        .map(|w| lay.window_slots(weights, w * width, (w + 1) * width))
        .max()
        .unwrap_or(0)
}

fn max_prefix_window(lay: &Layout, width: usize) -> u64 {
    (0..lay.np / width)
        .map(|w| lay.bucket_start((w + 1) * width) - lay.bucket_start(w * width))
        .max()
        .unwrap_or(0)
}

/// Runs the out-of-core sweep for `a(cfg.n_cells)`.
pub fn run<W: DiskWeight>(cfg: &RunConfig, ctx: W::Ctx) -> RunOutcome<W> {
    let t_start = Instant::now();
    assert!(cfg.n_cells >= 1, "the out-of-core driver needs N >= 1");
    let n = cfg.n_cells + 1;
    let j = if cfg.split == 0 { n / 2 } else { cfg.split };
    assert!(
        j >= 1 && j <= n - 2,
        "split column {j} outside 1 ..= {} (phase A needs the straddler, \
         phase B needs at least one layer)",
        n - 2
    );
    std::fs::create_dir_all(&cfg.dir).expect("run directory");

    let tabs = ChunkTables::new(n, 1);
    let layouts: Vec<Layout> = std::iter::once(Layout::new(&tabs, j, None))
        .chain((0..n).map(|p| Layout::new(&tabs, j, Some(p))))
        .collect();
    let lay_none = &layouts[0];
    let lay_bpj = &layouts[1 + j];
    let fam = |bp: Option<usize>| -> &Layout { &layouts[bp.map_or(0, |p| 1 + p)] };

    // Unit granularity: the largest that fits the cap, so units are few and
    // their spans long. Sized over *every* layer family the plan visits, not
    // just the largest one overall: where the blocked-candidate slot sits moves
    // which chunks carry a blocked block, and hence how the doubling falls
    // across units.
    let weights: Vec<Vec<u64>> = layouts.iter().map(Layout::prefix_weights).collect();
    let worst_suffix = |width: usize| -> u64 {
        layouts
            .iter()
            .zip(&weights)
            .map(|(l, w)| max_suffix_window(l, w, width))
            .max()
            .unwrap_or(0)
    };
    let worst_prefix = |width: usize| -> u64 {
        layouts
            .iter()
            .map(|l| max_prefix_window(l, width))
            .max()
            .unwrap_or(0)
    };
    let cap_slots = cfg.ram_cap / (2 * W::BYTES as u64);
    let mut swidth = lay_none.dim;
    while swidth > 2 && worst_suffix(swidth) > cap_slots {
        swidth /= 2;
    }
    let mut pwidth = lay_none.np;
    while pwidth > 1 && worst_prefix(pwidth) > cap_slots {
        pwidth /= 2;
    }
    let need = worst_suffix(swidth).max(worst_prefix(pwidth));
    assert!(
        need <= cap_slots,
        "--ram-cap {} B is too small: the smallest unit at split {j} needs {} B \
         for its two buffers",
        cfg.ram_cap,
        need * 2 * W::BYTES as u64
    );

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(cfg.threads)
        .build()
        .expect("rayon pool");
    let ntasks = pool.current_num_threads() * 4;

    let plan = layer_plan(n, Epilogue::Deferred);
    let rows = row_spans(&plan, n);
    let tag = W::mode_tag(ctx);

    let path0 = cfg.dir.join("arr0.bin");
    let path1 = cfg.dir.join("arr1.bin");
    let ckpt_path = cfg.dir.join("checkpoint.txt");
    let log_path = cfg.dir.join("run.log");

    let mut state = Checkpoint {
        version: 2,
        tag: tag.clone(),
        n_cells: cfg.n_cells,
        split: j,
        phases_done: 0,
        chain: [0u8; 32],
        array: [0u8; 32],
        bytes_read: 0,
        bytes_written: 0,
        transitions: 0,
        unledgered: 0,
    };
    let mut stage = vec![0u8; SLAB_BYTES];

    if cfg.resume {
        let got = Checkpoint::read(&ckpt_path)
            .expect("checkpoint missing or malformed (refusing to resume)");
        assert_eq!(got.tag, tag, "checkpoint arithmetic differs");
        assert_eq!(got.n_cells, cfg.n_cells, "checkpoint N differs");
        assert_eq!(got.split, j, "checkpoint split column differs");
        let (path, lay) = if got.phases_done.is_multiple_of(2) {
            (&path0, lay_none)
        } else {
            (&path1, lay_bpj)
        };
        let len = std::fs::metadata(path).expect("checkpointed array").len();
        assert_eq!(
            len,
            lay.total * W::BYTES as u64,
            "checkpointed array {} has the wrong size",
            path.display()
        );
        let checked = if got.version < 2 {
            "unchecked (version 1 checkpoint)".to_string()
        } else {
            let f = File::open(path).expect("open checkpointed array");
            let got_hash = pool.install(|| array_hash(&f, lay, W::BYTES, &mut stage));
            assert_eq!(
                hex(&got_hash),
                hex(&got.array),
                "checkpointed array {} does not match its recorded hash",
                path.display()
            );
            state.bytes_read += len;
            format!("array={}", hex(&got_hash))
        };
        // The interrupted phase wrote an unknown prefix of its output before it
        // died, and those bytes are not in the ledger: `bytes_written` counts
        // completed phases. Record the upper bound so the endurance total that
        // `CLAUDE.md` §8 asks for stays conservative rather than optimistic.
        let redo = if got.phases_done.is_multiple_of(2) {
            lay_bpj.total
        } else {
            lay_none.total
        } * W::BYTES as u64;
        let carried = state.bytes_read;
        state = got;
        state.version = 2;
        state.bytes_read += carried;
        state.unledgered += redo;
        log_line(
            &log_path,
            &format!(
                "resume phases_done={} chain={} bytes_written={} {checked} \
                 unledgered-writes<={}",
                state.phases_done,
                hex(&state.chain),
                state.bytes_written,
                state.unledgered
            ),
        );
    } else {
        // Seed: `s` at slot 0 as the single unmatched `)`, everything else free.
        let f0 = File::create(&path0).expect("create arr0");
        f0.set_len(lay_none.total * W::BYTES as u64)
            .expect("size arr0");
        let seed = Compact::new(u64::from(CLOSE), false);
        let (g, idx) = tabs.locate(seed.code);
        let off = lay_none.chunk_start((g as usize) & pmask_of(j), (g as usize) >> j) + idx;
        let mut one = vec![0u8; W::BYTES];
        W::one(ctx).write_le(&mut one);
        f0.write_all_at(&one, off * W::BYTES as u64)
            .expect("seed write");
        f0.sync_all().expect("seed sync");
        drop(f0);
        // Re-opened for reading: `File::create` gives a write-only handle, and
        // the checkpoint wants the hash of what is actually on the disk.
        let r0 = File::open(&path0).expect("reopen arr0");
        state.array = pool.install(|| array_hash(&r0, lay_none, W::BYTES, &mut stage));
        state.bytes_read += lay_none.total * W::BYTES as u64;
        let _ = std::fs::remove_file(&path1);
        // Commit the seed before any transition runs, so the chain starts from
        // an array something has signed and a run interrupted during phase 0
        // has a checkpoint to come back to.
        state.write(&ckpt_path);
        log_line(
            &log_path,
            &format!(
                "start N={} n={n} split={j} weight={tag} slots={} bp-slots={} \
                 suffix-unit={swidth} prefix-unit={pwidth} threads={} ram-cap={}",
                cfg.n_cells,
                lay_none.total,
                lay_bpj.total,
                pool.current_num_threads(),
                cfg.ram_cap
            ),
        );
    }

    let mut bufs: (Vec<W>, Vec<W>) = (
        vec![W::default(); need as usize],
        vec![W::default(); need as usize],
    );
    let mut off_in: Vec<u64> = Vec::new();
    let mut off_out: Vec<u64> = Vec::new();
    let mut scratch = LayerScratch::default();
    let mut max_unit_slots = 0u64;

    let total_phases = 2 * n;
    let stop_at = cfg
        .stop_after
        .map_or(total_phases, |k| (state.phases_done + k).min(total_phases));

    while state.phases_done < stop_at {
        let ph = state.phases_done;
        let row = ph / 2;
        let is_a = ph.is_multiple_of(2);
        let span = rows[row].clone();
        let cut = phase_cut(&plan[span.clone()], j);
        let planned: &[Layer] = if is_a {
            &plan[span.start..span.start + cut]
        } else {
            &plan[span.start + cut..span.end]
        };
        // `Deferred`'s forced down edges are the identity on the state space
        // (`engine2::is_identity_layer`, checked exhaustively there), and they
        // are half the plan. Skipping them is sound for the *phase* as well as
        // for a single layer: an identity layer has `bp_in == bp_out`, so the
        // family the phase starts and ends in is unchanged, and the phase
        // boundaries the hash chain commits to are the same arrays.
        let layers: Vec<Layer> = planned
            .iter()
            .copied()
            .filter(|l| !is_identity_layer(l))
            .collect();
        assert!(!layers.is_empty(), "empty phase at row {row}");
        assert_eq!(
            layers[0].bp_in, planned[0].bp_in,
            "skipping identity layers moved the phase's opening family"
        );
        assert_eq!(
            layers[layers.len() - 1].bp_out,
            planned[planned.len() - 1].bp_out,
            "skipping identity layers moved the phase's closing family"
        );

        let (fin_path, fout_path) = if is_a {
            (&path0, &path1)
        } else {
            (&path1, &path0)
        };
        let lay_first = fam(layers[0].bp_in);
        let lay_last = fam(layers[layers.len() - 1].bp_out);
        let fin = File::open(fin_path).expect("open input array");
        let fout = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(fout_path)
            .expect("open output array");
        fout.set_len(lay_last.total * W::BYTES as u64)
            .expect("size output array");

        let units: Vec<Unit> = if is_a {
            (0..lay_first.dim / swidth)
                .map(|w| Unit {
                    p0: 0,
                    p1: lay_first.np,
                    s0: w * swidth,
                    s1: (w + 1) * swidth,
                })
                .collect()
        } else {
            (0..lay_first.np / pwidth)
                .map(|w| Unit {
                    p0: w * pwidth,
                    p1: (w + 1) * pwidth,
                    s0: 0,
                    s1: lay_first.dim,
                })
                .collect()
        };

        let mut hashers: Vec<blake3::Hasher> =
            (0..lay_last.np).map(|_| blake3::Hasher::new()).collect();
        let t_phase = Instant::now();
        let mut phase_trans = 0u64;
        let mut phase_read = 0u64;
        let mut phase_written = 0u64;
        let mut complete = W::default();

        pool.install(|| {
            for &unit in &units {
                let slots = local_offsets(&tabs, lay_first, unit, &mut off_in);
                max_unit_slots = max_unit_slots.max(slots);
                assert!(
                    slots as usize <= bufs.0.len(),
                    "unit of {slots} slots exceeds the sized buffers"
                );
                for p in unit.p0..unit.p1 {
                    let lo = off_in[unit.lc_of(p, unit.s0)] as usize;
                    let len = lay_first.span_len(p, unit.s0, unit.s1) as usize;
                    if len == 0 {
                        continue;
                    }
                    phase_read += read_span(
                        &fin,
                        lay_first.chunk_start(p, unit.s0) * W::BYTES as u64,
                        &mut bufs.0[lo..lo + len],
                        &mut stage,
                        ctx,
                    );
                }

                let mut cur_lay = lay_first;
                for layer in &layers {
                    let next_lay = fam(layer.bp_out);
                    let out_slots = local_offsets(&tabs, next_lay, unit, &mut off_out);
                    assert!(
                        out_slots as usize <= bufs.1.len(),
                        "output unit of {out_slots} slots exceeds the sized buffers"
                    );
                    let (acc, trans) = run_layer(
                        &tabs,
                        layer,
                        n,
                        j,
                        unit,
                        &off_in,
                        &bufs.0[..],
                        &off_out,
                        &mut bufs.1[..out_slots as usize],
                        ctx,
                        ntasks,
                        &mut scratch,
                    );
                    complete.add_assign(&acc, ctx);
                    phase_trans += trans;
                    std::mem::swap(&mut bufs.0, &mut bufs.1);
                    std::mem::swap(&mut off_in, &mut off_out);
                    cur_lay = next_lay;
                }
                assert!(std::ptr::eq(cur_lay, lay_last), "phase ended off-family");

                for p in unit.p0..unit.p1 {
                    let lo = off_in[unit.lc_of(p, unit.s0)] as usize;
                    let len = lay_last.span_len(p, unit.s0, unit.s1) as usize;
                    if len == 0 {
                        continue;
                    }
                    phase_written += write_span(
                        &fout,
                        lay_last.chunk_start(p, unit.s0) * W::BYTES as u64,
                        &bufs.0[lo..lo + len],
                        &mut stage,
                        &mut hashers[p],
                    );
                }
            }
        });

        fout.sync_all().expect("sync output array");
        let phase_hash = chain_buckets(&hashers);
        let mut chain = blake3::Hasher::new();
        chain.update(&state.chain);
        chain.update(&phase_hash);
        state.chain = *chain.finalize().as_bytes();
        state.array = phase_hash;
        state.phases_done += 1;
        state.bytes_read += phase_read;
        state.bytes_written += phase_written;
        state.transitions += phase_trans;
        assert!(
            complete == W::default(),
            "Deferred epilogue absorbed weight through Complete"
        );
        state.write(&ckpt_path);

        let secs = t_phase.elapsed().as_secs_f64();
        let line = format!(
            "phase {ph}/{total_phases} row {row} {} units {} layers {}/{} secs {secs:.2} \
             trans {phase_trans} trans/s {:.3e} read {} written {} cum-written {} \
             phase-hash {} chain {}",
            if is_a { "A" } else { "B" },
            units.len(),
            layers.len(),
            planned.len(),
            phase_trans as f64 / secs.max(1e-9),
            phase_read,
            phase_written,
            state.bytes_written,
            hex(&phase_hash),
            hex(&state.chain)
        );
        log_line(&log_path, &line);
        if !cfg.quiet {
            println!("{line}");
        }
    }

    let answer = if state.phases_done == total_phases {
        let target = Compact::new(u64::from(CLOSE) << (2 * (n - 1)), false);
        Some(read_slot::<W>(&path0, lay_none, &tabs, j, target, ctx))
    } else {
        None
    };
    if !cfg.keep && state.phases_done == total_phases {
        let _ = std::fs::remove_file(&path0);
        let _ = std::fs::remove_file(&path1);
    }

    RunOutcome {
        answer,
        chain: state.chain,
        phases_done: state.phases_done,
        bytes_read: state.bytes_read,
        bytes_written: state.bytes_written,
        unledgered_writes: state.unledgered,
        transitions: state.transitions,
        secs: t_start.elapsed().as_secs_f64(),
        split: j,
        max_unit_slots,
        suffix_unit_keys: swidth,
        prefix_unit_keys: pwidth,
    }
}

fn log_line(path: &Path, line: &str) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("run log");
    writeln!(f, "{line}").expect("run log write");
}

fn read_slot<W: DiskWeight>(
    path: &Path,
    lay: &Layout,
    tabs: &ChunkTables,
    j: usize,
    st: Compact,
    ctx: W::Ctx,
) -> W {
    let (g, idx) = tabs.locate(st.code);
    let g = g as usize;
    let off = lay.chunk_start(g & pmask_of(j), g >> j) + idx;
    let f = File::open(path).expect("open array");
    let mut b = vec![0u8; W::BYTES];
    f.read_exact_at(&mut b, off * W::BYTES as u64)
        .expect("slot read");
    W::read_le(&b, ctx)
}

/// Every non-zero weight of the finished array, as the in-RAM engines report it.
///
/// Only for the bit-identity gate: it materialises the whole population.
pub fn final_population<W: DiskWeight>(
    cfg: &RunConfig,
    ctx: W::Ctx,
) -> std::collections::BTreeMap<Compact, W> {
    let n = cfg.n_cells + 1;
    let j = if cfg.split == 0 { n / 2 } else { cfg.split };
    let tabs = ChunkTables::new(n, 1);
    let lay = Layout::new(&tabs, j, None);
    let f = File::open(cfg.dir.join("arr0.bin")).expect("open arr0");
    let mut out = std::collections::BTreeMap::new();
    let zero = W::default();
    let (mut lbuf, mut rbuf) = (Vec::new(), Vec::new());
    let mut bytes = vec![0u8; W::BYTES * (1 << 12)];
    for p in 0..lay.np {
        for s in 0..lay.dim {
            let g = (p | (s << j)) as u32;
            let len = lay.chunk_len(&tabs, p, s) as usize;
            if len == 0 {
                continue;
            }
            bytes.resize(len * W::BYTES, 0);
            f.read_exact_at(&mut bytes, lay.chunk_start(p, s) * W::BYTES as u64)
                .expect("chunk read");
            tabs.for_each_in_chunk(g, &mut lbuf, &mut rbuf, |code, idx| {
                let i = idx as usize * W::BYTES;
                let w = W::read_le(&bytes[i..i + W::BYTES], ctx);
                if w != zero {
                    out.insert(Compact::new(code, false), w);
                }
            });
        }
    }
    out
}

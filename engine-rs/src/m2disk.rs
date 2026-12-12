//! Milestone M2: the out-of-core frontier sweep.
//!
//! The count array lives in a file and only one *unit* — a slice of the
//! `(P, S)` chunk grid — is resident at a time. The schedule is the two-phase
//! one of the paper's Section 4, which `src/m2proto.rs` validated in RAM: each
//! grid row is cut into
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
//! # The pipeline
//!
//! Units are read, computed and written on three threads of control instead of
//! one ([`RunConfig::overlap`], on by default). The reader fills the next unit
//! and the writer drains the previous one while the sweep computes the current
//! one, so a pass costs `max(compute, read + write)` rather than their sum —
//! the `a(26)` campaign measured a ~17 h I/O floor under ~31 h of compute per
//! pass, all of it idle CPU.
//!
//! Two unit buffers circulate through `mpsc` queues (free -> filled -> done
//! -> free) plus the compute stage's own scratch buffer, so the resident bound
//! is 3 unit buffers rather than 2: `1.5x --ram-cap`, or `2.5x` with the audit
//! snapshots on top. The reader takes a free buffer only once the writer has
//! released one, which is what pins the depth at one unit each side.
//!
//! Inside the reader, a unit's prefix-bucket spans are read
//! [`RunConfig::io_threads`] at a time rather than one at a time, because a
//! record-scale unit is thousands of small positioned reads and a disk paid one
//! request at a time answers in latency rather than in bandwidth
//! ([`SpanReader`]). The digests do not notice: one span is one whole bucket, so
//! spreading the spans over threads never splits a bucket's byte stream or
//! reorders it.
//!
//! Inside the writer, those same spans are snapped to page boundaries. A span
//! is 8-byte aligned and nothing more, and a partial page on a file whose
//! blocks already exist — every phase after the first — costs the kernel a
//! synchronous read before it will take the bytes. So the writer holds each
//! prefix bucket's last partial page back until that bucket's next span
//! completes it ([`SpanWriter`]). Which bytes go where is unchanged; the only
//! thing that moves is *when* some of them leave, and never past the end of the
//! phase that wrote them.
//!
//! Nothing a verifier sees moves, and each of the three checks keeps its
//! ordering premise by construction rather than by luck: the read-back digest
//! is taken in the reader over the bytes that actually came off the disk in
//! canonical `(P, S)` order, one whole prefix bucket per span whichever reader
//! thread fetches it; the audit snapshot is still taken in the compute
//! stage from the buffer the reader filled, before the first execution, and the
//! sampler is still drawn in unit order because the compute stage is one thread
//! taking a FIFO queue; and the write-side commitment stays in canonical order
//! because there is exactly one writer thread — the hashing is serialised, not
//! the disk. The checkpoint still goes down only after the writer is joined and
//! the output file is `fsync`ed.
//!
//! # The integrity layer (milestone M3)
//!
//! The paper's Section 5 layer, whose threat model is **random hardware
//! faults** — a mercurial core, a bad DIMM, a bit rotting between a write and
//! the read that follows it — and explicitly *not* a malicious prover. Nothing
//! here is a certificate and nothing here is called one.
//!
//! - every byte written is counted, printed per phase and appended to
//!   `run.log`, so the bytes written to each drive are on record;
//! - each prefix bucket is BLAKE3-hashed as it is written, the bucket hashes
//!   are chained in `P` order into a phase hash, and the phase hashes are
//!   chained into a run hash. The hash covers the array bytes only — never
//!   transition counts or live-state counts, which are prime-dependent
//!   (a state whose weight is `0` mod the prime is skipped), and never timings;
//! - each phase **re-derives the digest of the array it reads** and compares it
//!   with what the phase that wrote it committed to, so a byte that changes on
//!   disk between two phases stops the run instead of riding it to the answer
//!   (`RunConfig::verify_reads`);
//! - a randomly sampled fraction of units (`RunConfig::audit_rate`) is
//!   **recomputed from an input snapshot taken before the first execution** and
//!   compared bit for bit, which is the only check here that can see a compute
//!   fault: the hash chain binds what was written, not that it was computed
//!   right. Which units those are is a function of the recorded seed alone
//!   ([`expected_audited_units`]), so the per-phase count is recomputable by a
//!   verifier rather than taken on the run's word;
//! - a checkpoint is written after every phase, and `--resume` re-validates it
//!   against the files on disk and continues;
//! - a [`crate::manifest`] records the run's parameters and every phase's
//!   digest in an append-only, `mac`-chained file, so the run is auditable
//!   after the fact rather than only resumable.
//!
//! Because a bucket's bytes reach its hasher in canonical `(P, S)` order
//! whatever the unit granularity, the chain hash depends on the array contents
//! alone: two runs with different `--ram-cap` produce the same run hash, and so
//! do two runs with different audit rates.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Instant;

use rayon::prelude::*;

use crate::chunkidx::{ChunkTables, Layout};
use crate::engine2::{
    Epilogue, Layer, MAX_SUCC, Op2, Problem, Succ2, deferred_target, expand2_into, initial_state,
    is_identity_layer, layer_plan,
};
use crate::m2proto::{phase_cut, row_spans};
use crate::manifest::{self, ManifestWriter};
use crate::state2::Compact;
use crate::weight::{Mp32, Mp61, Packed2, Weight};

/// Bytes staged per positioned write, and per whole-file digest pass.
const SLAB_BYTES: usize = 32 << 20;

/// File-offset granularity every array write is snapped to ([`SpanWriter`]).
///
/// 4 KiB is the page-cache unit and the campaign volumes' ext4 block size. A
/// write that starts or ends inside a block the file already holds costs a
/// synchronous read of that block before the kernel will take the bytes, which
/// is what made the `a(27)` HDD tier's second and later phases ~20x slower than
/// their first.
const WRITE_ALIGN: u64 = 4096;

/// Bytes staged per positioned read, *per reader thread*.
///
/// Smaller than [`SLAB_BYTES`] because there are [`RunConfig::io_threads`] of
/// them: 16 x 4 MiB is the same 64 MiB the one read slab and the one write slab
/// cost between them before the reads were spread over threads. A span longer
/// than a slab is read in several ascending passes ([`read_span`]), so the slab
/// size is a staging choice and never a correctness one.
const READ_SLAB_BYTES: usize = 4 << 20;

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
    /// Slot width named by a [`DiskWeight::mode_tag`] string, for a verifier
    /// that has a manifest but not the type.
    fn tag_bytes(tag: &str) -> Option<usize> {
        match tag.split(':').next()? {
            "mp32" => Some(4),
            "packed2" | "mp61" => Some(8),
            _ => None,
        }
    }
    fn write_le(self, out: &mut [u8]);
    /// Whether a slot's bytes are a legal encoding — what `read_le` asserts.
    fn is_reduced(bytes: &[u8], ctx: Self::Ctx) -> bool;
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
    fn is_reduced(bytes: &[u8], ctx: Self::Ctx) -> bool {
        u32::from_le_bytes(bytes.try_into().expect("4 bytes")) < ctx.value()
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
    fn is_reduced(bytes: &[u8], ctx: Self::Ctx) -> bool {
        let v = u64::from_le_bytes(bytes.try_into().expect("8 bytes"));
        (v & 0xffff_ffff) < u64::from(ctx.p0.value()) && (v >> 32) < u64::from(ctx.p1.value())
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
    fn is_reduced(bytes: &[u8], _ctx: Self::Ctx) -> bool {
        u64::from_le_bytes(bytes.try_into().expect("8 bytes")) < crate::weight::P61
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
    /// already in registers — the schedule's claim that no transition leaves
    /// its unit (paper, Section 4) is cheap enough to check on every transition
    /// of a record-scale run.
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
/// (it switches a left end to a right end or back, never whether the slot holds
/// a loose end; paper, Section 4), so the output chunk agrees with the input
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
            let mut buf = [Succ2::Complete; MAX_SUCC];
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
    buf: &mut [Succ2; MAX_SUCC],
    acc: &mut W,
    transitions: &mut u64,
) {
    let k = expand2_into(layer, n, st, buf);
    *transitions += k as u64;
    for s in buf[..k].iter() {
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

/// Reads a span, and — when `hasher` is given — feeds the raw bytes into that
/// prefix bucket's read-back digest.
///
/// Hashing on the way *in* is what turns the chain from a record of what was
/// written into a check of what is still there: the bytes of one bucket reach
/// its hasher in canonical `(P, S)` order however the phase is cut into units
/// (phase A visits ascending suffix windows, phase B reads a whole bucket in one
/// unit), so the digest a phase derives from its input file is comparable with
/// the digest the phase that wrote that file committed to.
///
/// **Serial on purpose**, unlike [`write_span`]: one of these runs per reader
/// thread ([`SpanReader::read_unit`]), so the parallelism is across spans rather
/// than inside one. A nested `par_chunks_mut` here would run on whatever pool
/// the reader happens to be standing in — the sweep's, which is the thing the
/// I/O is trying not to wait for — and would let a reader steal another span
/// while it is half way through this one. A span longer than the staging slab
/// is read in several ascending passes, so its bytes still reach the hasher in
/// file order; `update` and `update_rayon` commit to the same digest, which the
/// run already depends on, since [`array_hash`] chains a bucket in slab-sized
/// pieces and [`write_unit`] in whole spans and `--resume` compares the two.
fn read_span<W: DiskWeight>(
    f: &File,
    file_off: u64,
    dst: &mut [W],
    stage: &mut [u8],
    ctx: W::Ctx,
    hasher: Option<&mut blake3::Hasher>,
) -> u64 {
    let bw = W::BYTES;
    let per = stage.len() / bw;
    let mut done = 0usize;
    let mut hasher = hasher;
    while done < dst.len() {
        let cnt = per.min(dst.len() - done);
        let bytes = &mut stage[..cnt * bw];
        f.read_exact_at(bytes, file_off + (done * bw) as u64)
            .expect("array read");
        if let Some(h) = hasher.as_deref_mut() {
            h.update(bytes);
        }
        for (d, s) in dst[done..done + cnt].iter_mut().zip(bytes.chunks_exact(bw)) {
            *d = W::read_le(s, ctx);
        }
        done += cnt;
    }
    (dst.len() * bw) as u64
}

/// One prefix bucket's page tail: bytes the writer has staged but held back,
/// because putting them on the disk now would land on a partial page.
///
/// `buf` is always shorter than [`WRITE_ALIGN`] and always sits at `off`, the
/// file offset immediately after the bucket's last written byte — which is
/// where the bucket's next span begins (see [`SpanWriter`]).
#[derive(Default)]
struct Carry {
    off: u64,
    buf: Vec<u8>,
    /// Whether this bucket has written anything in this phase. Its first write
    /// is the only one allowed to start off a page boundary, which is what the
    /// debug assert in [`SpanWriter::put`] checks.
    wrote: bool,
}

/// The writer stage: one page carry per prefix bucket, plus the byte ledger
/// those carries have to keep honest.
///
/// # Why the writes can be aligned at all
///
/// A phase writes **every** prefix bucket in full, in ascending file order
/// within the bucket, whichever shape its units have:
///
/// - phase A units are ascending suffix windows over every prefix key, so
///   bucket `p` is written once per unit, and window `w` ends exactly where
///   window `w + 1` starts: `chunk_start(p, s) + span_len(p, s, s')` is
///   `chunk_start(p, s')` for every layout family, because [`Layout::span_len`]
///   and [`Layout::chunk_start`] are the same prefix sum over the same `cum`
///   row with the same blocked-block multiplier ([`crate::chunkidx`]);
/// - phase B units are ranges of prefix keys over every suffix key, so bucket
///   `p` is written by exactly one unit, in one span covering the whole bucket.
///
/// Either way the bucket's bytes arrive as one ascending contiguous run
/// `[bucket_start(p), bucket_start(p + 1))`, so the writer can hold back the
/// last partial page and let the next span complete it. Two buckets can share
/// the page at their boundary, but never a byte, so the order the two halves go
/// down in does not matter.
///
/// # Why it is worth doing
///
/// A span is 8-byte aligned and nothing more. Writing it at its own offsets
/// leaves a partial page at each end, and on a file whose blocks already exist
/// — every phase after the first, since the two array files ping-pong — ext4
/// must **read** each of those blocks off the disk before it can take the
/// bytes. The `a(27)` fleet measured the result on the HDD tier: ~80 random
/// 4 KiB reads/s against ~100 writes/s, a writer running at ~5 MB/s, and a
/// phase heading for ~47 h instead of ~2.5 h. The boundary pages are not in the
/// page cache when the next unit gets to them because the streaming input has
/// evicted them in between.
///
/// With the carry a bucket pays at most two partial-page writes **per phase**
/// — its head page, and whatever [`SpanWriter::flush`] is left holding — rather
/// than two per span.
///
/// # What it does not change
///
/// The bytes on the disk, and where they are. Each is written exactly once,
/// at the offset it always had: [`SpanWriter::flush`] asserts that the bytes
/// handed to `pwrite` sum to the bytes the spans staged. The commitment hashes
/// see the span bytes *before* any of this, in span order, so every digest,
/// manifest line and residue is what the unaligned writer produced.
struct SpanWriter {
    /// Indexed by prefix key; `np = 1 << j` of them, each holding under a
    /// page, so at most 32 MiB at the `a(27)` split of 13.
    carry: Vec<Carry>,
    /// Bytes staged by [`SpanWriter::write_span`], which is what the phase
    /// ledger counts.
    staged: u64,
    /// Bytes handed to `pwrite`. Equal to `staged` once the carries are
    /// flushed, and that is the invariant that says nothing was dropped or
    /// written twice.
    written: u64,
    /// Positioned writes issued, and how many of them started off a page
    /// boundary. Diagnostics for the unit tests below; nothing reads them at
    /// run time.
    writes: u64,
    unaligned: u64,
}

impl SpanWriter {
    fn new(np: usize) -> Self {
        SpanWriter {
            carry: (0..np).map(|_| Carry::default()).collect(),
            staged: 0,
            written: 0,
            writes: 0,
            unaligned: 0,
        }
    }

    /// One positioned write, plus the alignment bookkeeping.
    fn put(&mut self, f: &File, p: usize, off: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        debug_assert!(
            off.is_multiple_of(WRITE_ALIGN) || !self.carry[p].wrote,
            "prefix bucket {p} wrote {} B at {off}, off a page boundary and not its head page",
            bytes.len()
        );
        self.carry[p].wrote = true;
        f.write_all_at(bytes, off).expect("array write");
        self.written += bytes.len() as u64;
        self.writes += 1;
        if !off.is_multiple_of(WRITE_ALIGN) {
            self.unaligned += 1;
        }
    }

    /// Stages one span of prefix bucket `p`, hashes it, and writes as much of
    /// the bucket's byte stream as ends on a page boundary.
    ///
    /// `stage`'s first [`WRITE_ALIGN`] bytes are head room: the carry is copied
    /// in there so that it and the slab that continues it go out as **one**
    /// write. The rest of the slab is the encode buffer, so a span longer than
    /// it still goes out in several ascending passes exactly as before.
    ///
    /// The hasher is fed the span's own bytes, in file order, before any of
    /// the alignment — [`array_hash`] chains a bucket in slab-sized pieces and
    /// this in whole spans, and BLAKE3 is a streaming hash, so the two agree.
    fn write_span<W: DiskWeight>(
        &mut self,
        f: &File,
        p: usize,
        file_off: u64,
        src: &[W],
        stage: &mut [u8],
        hasher: &mut blake3::Hasher,
    ) -> u64 {
        let bw = W::BYTES;
        let room = WRITE_ALIGN as usize;
        let per = stage.len().saturating_sub(room) / bw;
        assert!(per > 0, "the staging slab must hold a page and a slot");

        // Pending bytes live in `stage[room - pend .. room]` and belong at the
        // `pend` file offsets below the next byte to be staged.
        let mut pend = self.carry[p].buf.len();
        let mut at = file_off;
        if pend > 0 {
            assert_eq!(
                self.carry[p].off + pend as u64,
                file_off,
                "prefix bucket {p} carries {pend} B at {} that do not abut its next span at \
                 {file_off}: the bucket's spans are not the contiguous ascending run the \
                 carry assumes",
                self.carry[p].off
            );
            stage[room - pend..room].copy_from_slice(&self.carry[p].buf);
        }

        let mut done = 0usize;
        while done < src.len() {
            let cnt = per.min(src.len() - done);
            let n = cnt * bw;
            {
                let bytes = &mut stage[room..room + n];
                bytes
                    .par_chunks_mut((1 << 14) * bw)
                    .zip(src[done..done + cnt].par_chunks(1 << 14))
                    .for_each(|(b, s)| {
                        for (bb, ss) in b.chunks_exact_mut(bw).zip(s.iter()) {
                            ss.write_le(bb);
                        }
                    });
                hasher.update_rayon(bytes);
            }
            let (lo, hi) = (room - pend, room + n);
            let start = at - pend as u64;
            let end = at + n as u64;
            // The last page boundary the staged bytes reach. Everything below
            // it goes now; the remainder waits for the bucket's next span.
            let cut = end - end % WRITE_ALIGN;
            let wlen = if cut > start {
                (cut - start) as usize
            } else {
                0
            };
            self.put(f, p, start, &stage[lo..lo + wlen]);
            let tail = hi - (lo + wlen);
            debug_assert!(tail < room, "a page tail of {tail} B is not a page tail");
            stage.copy_within(lo + wlen..hi, room - tail);
            pend = tail;
            at = end;
            done += cnt;
        }

        let c = &mut self.carry[p];
        c.off = at - pend as u64;
        c.buf.clear();
        c.buf.extend_from_slice(&stage[room - pend..room]);
        let bytes = (src.len() * bw) as u64;
        self.staged += bytes;
        bytes
    }

    /// Writes every carry out and empties the writer for the next phase.
    ///
    /// These are the partial-page writes the carry cannot avoid — one per
    /// non-empty prefix bucket, against one per span without it. It must run
    /// before the phase `fsync`s its output, and hence before any digest,
    /// manifest line or checkpoint commits to that phase.
    ///
    /// A run that dies before this leaves the output file short of up to
    /// `np x 4 KiB`. That is safe for the same reason a torn output always
    /// was: `--resume` re-hashes the *checkpointed* array, which is the
    /// interrupted phase's **input**, and redoes the phase from it, rewriting
    /// every byte of the output. Nothing ever reads the output of a phase that
    /// did not commit.
    fn flush(&mut self, f: &File) {
        for p in 0..self.carry.len() {
            // Moved out and put back rather than borrowed, so that `put` can
            // take the writer; the allocation is reused, not freed.
            let (off, buf) = {
                let c = &mut self.carry[p];
                (c.off, std::mem::take(&mut c.buf))
            };
            self.put(f, p, off, &buf);
            let c = &mut self.carry[p];
            c.buf = buf;
            c.buf.clear();
            c.wrote = false;
        }
        assert_eq!(
            self.written, self.staged,
            "the writer put {} B on the disk for {} B of spans",
            self.written, self.staged
        );
    }
}

/// One prefix bucket's whole share of a unit: where it lives in the file, the
/// slice of the unit buffer it fills, and the bucket digest its bytes belong to.
struct SpanTask<'a, W> {
    file_off: u64,
    dst: &'a mut [W],
    hasher: Option<&'a mut blake3::Hasher>,
}

/// The reader's staging slabs, and the pool a unit's spans are read on.
///
/// # Why the spans of a unit are read concurrently
///
/// A unit is one positioned read per prefix bucket. At the `a(27)` geometry —
/// 8192 buckets, 16384 suffix keys, 4096 units to a phase, hence ~32 KB a span —
/// a serial reader asks the disk for 8192 unrelated 32 KB blocks *one at a
/// time*, and on a network volume it is then paid in latency rather than in
/// bandwidth, with the read queue starving the writer sharing the phase.
/// `io_threads` spans in flight multiply the queue depth the disk sees by
/// `io_threads`. (The `a(26)` geometry had ~720 KB spans and never showed
/// this.) The fleet's ~30 MB/s on `pd-standard` and ~280 MB/s on `pd-balanced`
/// do not measure this latency: they were phase-B reads of whole buckets, bound
/// by the device's read-ahead window (README, "Reading a unit's spans
/// concurrently").
///
/// # Why that cannot move the read-back digest
///
/// `hashers[p]` is per prefix bucket, and a unit contributes **exactly one**
/// span to each `p`: bucket `p`'s whole share of the unit, `span_len(p, s0, s1)`
/// slots at `chunk_start(p, s0)`. So no bucket is split across two tasks, no two
/// tasks touch the same hasher, and each bucket hasher is fed one contiguous
/// ascending byte range per unit. *Which* thread feeds it, and when, is not
/// observable in a digest. Across units nothing moves either: the reader still
/// takes units in index order and finishes one before it starts the next, so a
/// bucket's ranges arrive exactly as the one-at-a-time reader delivered them —
/// ascending suffix windows in phase A, the whole bucket in a single unit in
/// phase B. That is the canonical `(P, S)` order the write side committed in,
/// which is the premise the read-back check rests on.
struct SpanReader {
    /// `None` at one thread: the spans are then read in order on the calling
    /// thread and nothing is spawned, which is what the engine did before this
    /// knob existed.
    pool: Option<rayon::ThreadPool>,
    /// One staging slab per reader thread, so no two concurrent reads share one.
    stages: Vec<Vec<u8>>,
}

impl SpanReader {
    fn new(threads: usize) -> Self {
        assert!(threads >= 1, "io_threads must be at least 1");
        // Its own pool, neither the sweep's nor the writer's. A reader blocked
        // in `pread` holds its thread, so sharing the sweep's pool would queue
        // compute behind the disk, and sharing the writer's would queue the
        // writer behind `io_threads` blocking reads — which is the starvation
        // this exists to fix, moved one level in.
        let pool = (threads > 1).then(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .thread_name(|i| format!("m2-read-{i}"))
                .build()
                .expect("reader pool")
        });
        SpanReader {
            pool,
            stages: (0..threads).map(|_| vec![0u8; READ_SLAB_BYTES]).collect(),
        }
    }

    fn threads(&self) -> usize {
        self.stages.len()
    }

    /// Reads one unit's input spans into `buf`, one positioned span per prefix
    /// bucket.
    ///
    /// Returns the unit's slot count and the bytes read, and leaves `off`
    /// holding the unit's local offsets in `lay`. The three pipeline stages each
    /// recompute those offsets rather than share one vector: it is a prefix sum
    /// over the unit's chunks — microseconds against the seconds of I/O it
    /// addresses — and sharing it would couple stages that otherwise touch
    /// nothing in common.
    ///
    /// The read-back digest is taken **here**, over the bytes that actually came
    /// off the disk; see the type's own documentation for why spreading the
    /// spans over threads cannot move it.
    #[allow(clippy::too_many_arguments)]
    fn read_unit<W: DiskWeight>(
        &mut self,
        tabs: &ChunkTables,
        lay: &Layout,
        unit: Unit,
        f: &File,
        buf: &mut [W],
        off: &mut Vec<u64>,
        ctx: W::Ctx,
        hashers: Option<&mut [blake3::Hasher]>,
    ) -> (usize, u64) {
        let slots = local_offsets(tabs, lay, unit, off) as usize;
        assert!(
            slots <= buf.len(),
            "unit of {slots} slots exceeds the sized buffers"
        );
        let SpanReader { pool, stages } = self;

        // One task per non-empty bucket, ascending. The buffer is peeled in the
        // same order with `split_at_mut` and the bucket hashers are handed out
        // one apiece, so the tasks own disjoint `&mut` slices and disjoint
        // hashers — no `unsafe`, and nothing to argue about at run time beyond
        // the two asserts below.
        let mut tasks: Vec<SpanTask<'_, W>> = Vec::with_capacity(unit.p1 - unit.p0);
        let mut rest: &mut [W] = &mut buf[..slots];
        let mut hs = hashers.map(|h| h[unit.p0..unit.p1].iter_mut());
        for p in unit.p0..unit.p1 {
            // Taken for every bucket, empty or not, so the hasher stays paired
            // with its own `p`.
            let hasher = hs.as_mut().and_then(Iterator::next);
            let lo = off[unit.lc_of(p, unit.s0)] as usize;
            let len = lay.span_len(p, unit.s0, unit.s1) as usize;
            if len == 0 {
                continue;
            }
            assert_eq!(
                lo,
                slots - rest.len(),
                "prefix bucket {p}'s span does not begin where the last one ended"
            );
            let (dst, tail) = rest.split_at_mut(len);
            rest = tail;
            tasks.push(SpanTask {
                file_off: lay.chunk_start(p, unit.s0) * W::BYTES as u64,
                dst,
                hasher,
            });
        }
        assert!(rest.is_empty(), "the unit's spans must tile its buffer");

        let Some(pool) = pool.as_ref() else {
            let stage = &mut stages[0];
            let mut bytes = 0u64;
            for t in tasks {
                bytes += read_span(f, t.file_off, t.dst, stage, ctx, t.hasher);
            }
            return (slots, bytes);
        };

        // A mutex over the task iterator rather than an atomic cursor into a
        // shared list: the payload is a `&mut` slice and a `&mut` hasher, and
        // those cannot be taken out of a shared list without `unsafe`. The
        // schedule is the one an atomic cursor would give — whoever is free
        // takes the next span — and the lock is held for a move, never for the
        // I/O.
        let workers = stages.len().min(tasks.len());
        let bytes = AtomicU64::new(0);
        let queue = Mutex::new(tasks.into_iter());
        pool.in_place_scope(|sc| {
            for stage in stages[..workers].iter_mut() {
                let (queue, bytes) = (&queue, &bytes);
                sc.spawn(move |_| {
                    loop {
                        let next = queue.lock().expect("span queue").next();
                        let Some(t) = next else { break };
                        let got = read_span(f, t.file_off, t.dst, stage, ctx, t.hasher);
                        bytes.fetch_add(got, Ordering::Relaxed);
                    }
                });
            }
        });
        (slots, bytes.into_inner())
    }
}

/// Tells the kernel how the phase about to run will read its input array.
///
/// A phase-A unit takes a short span from every prefix bucket, so the file is
/// touched at `np` unrelated offsets and read-ahead is pure waste. The `a(27)`
/// fleet needs a large window on its scratch volumes for the sequential reads
/// elsewhere — `read_ahead_kb=16384` took a sequential stream from 24 to
/// 249 MB/s — and that same window turns each ~64 KB span into ~230 KB off the
/// device (227 KB average request, measured), holding the useful read rate to
/// ~60 MB/s on the HDD tier and ~175 MB/s on the SSD one whatever
/// [`RunConfig::io_threads`] is. Phase B reads one contiguous span per unit and
/// the resume re-hash streams whole files, so both want the window kept; the
/// choice is therefore made per open file description here rather than per
/// device.
///
/// This is advice and nothing else: it cannot move a byte, a digest, the byte
/// ledger or a `run.log` field. The output file is deliberately left on the
/// default — its writes are ascending within a bucket and page-aligned
/// ([`SpanWriter`]).
#[cfg(target_os = "linux")]
fn advise_input_reads(f: &File, scattered: bool) {
    use std::os::unix::io::AsRawFd;
    let advice = if scattered {
        libc::POSIX_FADV_RANDOM
    } else {
        libc::POSIX_FADV_NORMAL
    };
    // Best effort: a filesystem that does not implement the hint returns an
    // error, and the phase then reads exactly as it did before.
    unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, advice) };
}

#[cfg(not(target_os = "linux"))]
fn advise_input_reads(_f: &File, _scattered: bool) {}

impl SpanWriter {
    /// Writes one unit's output spans out of `buf`, one positioned span per
    /// prefix bucket, ascending, hashing each into that bucket's commitment.
    ///
    /// `off` is recomputed from `lay` rather than inherited from the phase,
    /// which is what lets the write run on its own thread: [`run_unit`] leaves
    /// the very same offsets behind (its last layer's output family *is*
    /// `lay`), so the two derivations agree by construction.
    ///
    /// Returns the bytes the spans hold, which is the figure the phase ledger
    /// and the manifest carry — not the bytes this call happened to hand the
    /// kernel, which differ by whatever the page carries are holding at the
    /// moment. The two agree at [`SpanWriter::flush`], which asserts it.
    ///
    /// An empty span moves nothing: `chunk_start(p, s1) == chunk_start(p, s0)`
    /// when `span_len` is zero, so skipping it leaves the bucket's stream
    /// contiguous.
    #[allow(clippy::too_many_arguments)]
    fn write_unit<W: DiskWeight>(
        &mut self,
        tabs: &ChunkTables,
        lay: &Layout,
        unit: Unit,
        f: &File,
        buf: &[W],
        off: &mut Vec<u64>,
        stage: &mut [u8],
        hashers: &mut [blake3::Hasher],
    ) -> u64 {
        assert!(
            unit.p1 <= self.carry.len(),
            "unit {unit:?} reaches past the writer's {} page carries",
            self.carry.len()
        );
        local_offsets(tabs, lay, unit, off);
        let mut bytes = 0u64;
        for p in unit.p0..unit.p1 {
            let lo = off[unit.lc_of(p, unit.s0)] as usize;
            let len = lay.span_len(p, unit.s0, unit.s1) as usize;
            if len == 0 {
                continue;
            }
            bytes += self.write_span(
                f,
                p,
                lay.chunk_start(p, unit.s0) * W::BYTES as u64,
                &buf[lo..lo + len],
                stage,
                &mut hashers[p],
            );
        }
        bytes
    }
}

// ---------------------------------------------------------------------------
// One unit through a whole phase
// ---------------------------------------------------------------------------

/// The layout of one layer family.
fn fam(layouts: &[Layout], bp: Option<usize>) -> &Layout {
    &layouts[bp.map_or(0, |p| 1 + p)]
}

/// Takes one loaded unit through every layer of a phase.
///
/// On entry `bufs.0[..in_slots]` holds the unit in `off_in` order; on return it
/// holds the phase's output in the returned slot count, again in `off_in` order
/// (the two buffers and the two offset vectors are swapped per layer). Pulling
/// this out of the phase loop is what makes the spot-check audit possible at
/// all: the audit runs it twice on the same input bytes and compares.
#[allow(clippy::too_many_arguments)]
fn run_unit<W: DiskWeight>(
    tabs: &ChunkTables,
    layouts: &[Layout],
    layers: &[Layer],
    n: usize,
    j: usize,
    unit: Unit,
    bufs: &mut (Vec<W>, Vec<W>),
    off_in: &mut Vec<u64>,
    off_out: &mut Vec<u64>,
    ctx: W::Ctx,
    ntasks: usize,
    scratch: &mut LayerScratch,
) -> (W, u64, usize) {
    let mut acc = W::default();
    let mut transitions = 0u64;
    let mut out_slots = 0usize;
    for layer in layers {
        let next_lay = fam(layouts, layer.bp_out);
        let os = local_offsets(tabs, next_lay, unit, off_out) as usize;
        assert!(
            os <= bufs.1.len(),
            "output unit of {os} slots exceeds the sized buffers"
        );
        let (a, t) = run_layer(
            tabs,
            layer,
            n,
            j,
            unit,
            off_in,
            &bufs.0[..],
            off_out,
            &mut bufs.1[..os],
            ctx,
            ntasks,
            scratch,
        );
        acc.add_assign(&a, ctx);
        transitions += t;
        std::mem::swap(&mut bufs.0, &mut bufs.1);
        std::mem::swap(off_in, off_out);
        out_slots = os;
    }
    (acc, transitions, out_slots)
}

/// Index of the first slot where two output buffers differ.
fn first_difference<W: PartialEq>(a: &[W], b: &[W]) -> Option<usize> {
    a.iter().zip(b).position(|(x, y)| x != y)
}

// ---------------------------------------------------------------------------
// Audit sampling
// ---------------------------------------------------------------------------

/// SplitMix64: the audit sampler.
///
/// Deliberately trivial and self-contained — the point is that a verifier with
/// the manifest's `audit_seed` can say exactly which units were audited, so the
/// sampling has to be a documented function of the seed and nothing else.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Per-phase audit stream.
///
/// Seeded from `(seed, phase)` rather than run once end to end, so which units
/// are audited survives a resume: an interrupted phase re-audits exactly the
/// units it would have.
fn audit_stream(seed: u64, phase: usize) -> SplitMix64 {
    let mut h = blake3::Hasher::new();
    h.update(&seed.to_le_bytes());
    h.update(&(phase as u64).to_le_bytes());
    let d = h.finalize();
    SplitMix64(u64::from_le_bytes(d.as_bytes()[..8].try_into().expect("8")))
}

/// The draw a unit is audited under, as a `u64` threshold.
///
/// One definition, used by the run loop and by [`expected_audited_units`], so a
/// verifier's recomputation cannot drift from what the run did.
fn audit_cut_of(rate: f64) -> u64 {
    (rate * 2f64.powi(64)) as u64
}

/// How many units phase `phase` must have audited, from the manifest's own
/// `(audit_rate, audit_seed, units)` and nothing else.
///
/// The per-phase `audited=` count in a manifest is otherwise **self-reported**:
/// a run that logged a number it did not earn would read as covered. This is
/// the recomputation that makes it checkable — the sampler is a documented
/// function of the seed, so anyone holding the manifest can rerun the draws
/// without rerunning the phase. `bin/m3verify` fails a run whose recorded count
/// is not this one.
///
/// The two ends of the rate are special-cased exactly as the run loop does
/// them: at rate `0` no draw is taken at all, and at rate `>= 1` every unit is
/// audited without one.
pub fn expected_audited_units(rate: f64, seed: u64, phase: usize, units: u64) -> u64 {
    if rate <= 0.0 {
        return 0;
    }
    if rate >= 1.0 {
        return units;
    }
    let cut = audit_cut_of(rate);
    let mut rng = audit_stream(seed, phase);
    (0..units).filter(|_| rng.next_u64() < cut).count() as u64
}

// ---------------------------------------------------------------------------
// Deliberate corruption, for the tamper-injection gates
// ---------------------------------------------------------------------------

/// A fault the run injects into itself so a check can be seen to fire.
///
/// Present in the shipping binary rather than behind `cfg(test)` because the
/// M3 gate is an end-to-end demonstration on a real run directory, not a unit
/// test — `tools/m3_demo.sh` drives these from the command line. Every variant
/// is inert unless asked for, and `m2run` prints a banner when one is armed so
/// no fault-injected run can be mistaken for a real one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Flip one bit of the *replayed* output of the first audited unit, as a
    /// transient compute fault in the second execution would.
    AuditReplay,
    /// Flip one bit of the array file this phase just wrote, after its digest
    /// was taken — bit rot between a write and the read that follows it.
    WrittenBit { phase: usize },
}

impl Fault {
    /// `audit-replay` or `written-bit:<phase>`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.split_once(':') {
            None if s == "audit-replay" => Some(Fault::AuditReplay),
            Some(("written-bit", p)) => Some(Fault::WrittenBit {
                phase: p.parse().ok()?,
            }),
            _ => None,
        }
    }
}

/// Flips the low bit of the first slot at or after `from` whose flipped form is
/// still a legal residue, so the corruption is caught by the digest rather than
/// by `read_le`'s reduction assert. Returns the slot index.
fn flip_one_slot_bit<W: DiskWeight>(path: &Path, total_slots: u64, from: u64, ctx: W::Ctx) -> u64 {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open array for fault injection");
    let mut b = vec![0u8; W::BYTES];
    for slot in from..total_slots {
        f.read_exact_at(&mut b, slot * W::BYTES as u64)
            .expect("fault read");
        b[0] ^= 1;
        if W::is_reduced(&b, ctx) {
            f.write_all_at(&b, slot * W::BYTES as u64)
                .expect("fault write");
            f.sync_all().expect("fault sync");
            return slot;
        }
        b[0] ^= 1;
    }
    panic!("no slot in {} could take a bit flip", path.display());
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct RunConfig {
    /// `N`, the grid side in cells.
    pub n_cells: usize,
    /// What the sweep counts. Recorded in the manifest, and the only thing that
    /// changes the state family the files hold.
    pub problem: Problem,
    /// Split column; `0` picks `n / 2`.
    pub split: usize,
    pub dir: PathBuf,
    /// Bytes the two in-RAM unit buffers may occupy together — the sizing knob
    /// for the unit granularity, not the run's whole footprint.
    ///
    /// What is actually resident, in units of `ram_cap / 2`:
    ///
    /// | | units | with `audit_rate > 0` |
    /// | --- | --- | --- |
    /// | `overlap = false` | 2 (`ram_cap`) | up to 4 (`2 * ram_cap`) |
    /// | `overlap = true` | 3 (`1.5 * ram_cap`) | up to 5 (`2.5 * ram_cap`) |
    ///
    /// The pipeline's third buffer is the one the reader fills or the writer
    /// drains while the other two are in the sweep; the audit's two snapshots
    /// grow to the largest audited unit's input and output. Size a machine for
    /// the right-hand column whenever audits are on.
    pub ram_cap: u64,
    /// Rayon workers; `0` means one per core.
    pub threads: usize,
    /// Reader threads a unit's prefix-bucket spans are shared over.
    ///
    /// A unit is one positioned read per prefix bucket, and a lone reader keeps
    /// exactly one of them in flight — fine at the `a(26)` geometry's ~720 KB
    /// spans, ruinous at `a(27)`'s ~32 KB ones on a network disk, where the pass
    /// becomes latency- rather than bandwidth-bound (see [`SpanReader`]). `K`
    /// readers give the disk queue depth `K`.
    ///
    /// `1` reads the spans one at a time on the reader's own thread, which is
    /// what the engine did before this knob existed. Costs `K x 4 MiB` of
    /// staging slabs on top of [`RunConfig::ram_cap`]. Like
    /// [`RunConfig::overlap`] it is a scheduling choice and nothing a verifier
    /// can see: it is not in the manifest, and two runs that differ only in it
    /// produce the same bytes, the same digests and the same residue.
    pub io_threads: usize,
    pub resume: bool,
    /// Stop cleanly after this many phases, for the resume test.
    pub stop_after: Option<usize>,
    /// Keep the array files after the run (needed to read the population back).
    pub keep: bool,
    pub quiet: bool,
    /// Probability that a unit is recomputed from its input snapshot and its
    /// output compared bit for bit. `0` disables the audit.
    pub audit_rate: f64,
    /// Seed of the audit sampler, recorded in the manifest so an auditor can
    /// say which units were checked.
    pub audit_seed: u64,
    /// Re-derive each phase's input digest as it is read and compare it with
    /// the digest the phase that wrote it committed to.
    pub verify_reads: bool,
    /// Deliberate corruption, for the tamper-injection gates. Always `None` in
    /// a real run.
    pub fault: Option<Fault>,
    /// Run the unit reads, the compute and the unit writes as a three-stage
    /// pipeline instead of strictly one after another.
    ///
    /// On by default. It costs one more unit buffer (see [`RunConfig::ram_cap`])
    /// and changes nothing a verifier can see: `--no-overlap` exists to measure
    /// what it bought, not because the two answers can differ.
    pub overlap: bool,
}

/// Default audit rate: the integrity layer asks for randomised spot-check
/// re-execution, and 1/64 costs ~1.6% of compute for a 1 - (63/64)^u chance of
/// covering any given fault-prone unit over `u` units of a run.
pub const DEFAULT_AUDIT_RATE: f64 = 1.0 / 64.0;

impl RunConfig {
    pub fn new(n_cells: usize, dir: impl Into<PathBuf>) -> Self {
        RunConfig {
            n_cells,
            problem: Problem::Saw,
            split: 0,
            dir: dir.into(),
            ram_cap: 8 << 30,
            threads: 0,
            io_threads: DEFAULT_IO_THREADS,
            resume: false,
            stop_after: None,
            keep: false,
            quiet: true,
            audit_rate: 0.0,
            audit_seed: DEFAULT_AUDIT_SEED,
            verify_reads: true,
            fault: None,
            overlap: true,
        }
    }
}

/// A fixed default seed, so an unconfigured run is still reproducible from its
/// manifest rather than from an unrecorded source of entropy.
pub const DEFAULT_AUDIT_SEED: u64 = 0x5eed_0000_0000_0033;

/// Default reader threads ([`RunConfig::io_threads`]).
///
/// Sixteen because the campaign disks are the constraint, not the CPU: the read
/// side of a pass is a queue-depth-1 stream of small positioned reads, and a
/// network volume needs tens of requests outstanding to reach its rated
/// throughput. The threads are blocked in `pread`, not running, so the figure is
/// unrelated to the core count.
pub const DEFAULT_IO_THREADS: usize = 16;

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
    /// Units taken through a phase, and how many of them were recomputed and
    /// compared.
    pub units: u64,
    pub audited_units: u64,
    /// Seconds spent inside the audit's second execution and its comparison.
    pub audit_secs: f64,
    /// Seconds the reader spent moving unit inputs — I/O, decode and read-back
    /// hashing. Concurrent with `compute_secs` when `overlap` is on, so the
    /// four figures below sum to more than the wall clock by design.
    pub read_secs: f64,
    /// Seconds inside [`run_unit`], including the audit's replay.
    pub compute_secs: f64,
    /// Seconds the writer spent encoding, hashing and writing unit outputs.
    pub write_secs: f64,
    /// Seconds the compute stage waited for a unit to be read. The number the
    /// overlap exists to drive to zero: it is what is left of the I/O once the
    /// pipeline has hidden what it can.
    pub stall_secs: f64,
    /// Whether the run pipelined its I/O against its compute.
    pub overlap: bool,
    /// The run manifest.
    pub manifest: PathBuf,
    /// The manifest's own last `mac`, i.e. its commitment to itself.
    pub manifest_mac: [u8; 32],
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
    /// What the run counts. Deliberately *not* a version bump: a checkpoint
    /// written before this field existed reads as [`Problem::Saw`], which is
    /// the only thing the engine could have been doing then, so a fleet run
    /// interrupted under the older binary still resumes.
    problem: Problem,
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
    /// SSD-endurance total on record stays conservative.
    unledgered: u64,
}

impl Checkpoint {
    /// Writes to a temp file, fsyncs it, renames, then fsyncs the directory —
    /// so the checkpoint survives power loss, not only a `SIGKILL`.
    fn write(&self, path: &Path) {
        let body = format!(
            "version=2\ntag={}\nproblem={}\nn_cells={}\nsplit={}\nphases_done={}\nchain={}\n\
             array={}\nbytes_read={}\nbytes_written={}\ntransitions={}\n\
             unledgered_writes={}\n",
            self.tag,
            self.problem.tag(),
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
        // Absent means `saw`; present but unrecognised is a malformed
        // checkpoint, not a silent fallback.
        let problem = match get("problem") {
            None => Problem::Saw,
            Some(t) => Problem::parse(&t)?,
        };
        Some(Checkpoint {
            version,
            tag: get("tag")?,
            problem,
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

/// The problem a manifest's header records, for the `--resume` cross-check.
///
/// Only the header is read, and only through [`manifest::parse`] — the same
/// strictness [`ManifestWriter::append_to`] applies a few lines later — so this
/// adds no new way for a healthy interrupted run to be refused, and it fails
/// with the same words. A header with no `problem=` predates the variants and
/// can only have been `saw`.
fn manifest_problem(path: &Path) -> Problem {
    fn damaged(why: &str) -> ! {
        panic!("refusing to resume onto a damaged manifest: {why}")
    }
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| damaged(&e.to_string()));
    let records = manifest::parse(&text).unwrap_or_else(|e| damaged(&e));
    let head = records
        .first()
        .filter(|r| r.kind == "run")
        .unwrap_or_else(|| damaged("it does not start with a run record"));
    match head.get("problem") {
        None => Problem::Saw,
        Some(tag) => Problem::parse(tag).unwrap_or_else(|| {
            panic!(
                "manifest {} names an unknown problem {tag:?}",
                path.display()
            )
        }),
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

/// The digest of an array file on disk, for a verifier that has a manifest and
/// a retained `arr0.bin` but not the run.
///
/// `slot_bytes` comes from the manifest's `weight=` tag via
/// [`DiskWeight::tag_bytes`], so no weight type is needed here.
pub fn array_file_digest(
    path: &Path,
    problem: Problem,
    n_cells: usize,
    split: usize,
    slot_bytes: usize,
) -> Result<[u8; 32], String> {
    let n = n_cells + 1;
    let j = if split == 0 { n / 2 } else { split };
    let tabs = ChunkTables::new(n, problem.h0());
    let lay = Layout::new(&tabs, j, None);
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len != lay.total * slot_bytes as u64 {
        return Err(format!(
            "{} is {len} B; the N = {n_cells} split {j} array is {} B",
            path.display(),
            lay.total * slot_bytes as u64
        ));
    }
    let mut stage = vec![0u8; SLAB_BYTES];
    Ok(array_hash(&f, &lay, slot_bytes, &mut stage))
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

/// The column a config's `--split` asks for; `0` means the middle.
///
/// Shared, so [`plan`] and [`run`] cannot disagree about which column a row is
/// cut at.
fn split_column(n: usize, split: usize) -> usize {
    let j = if split == 0 { n / 2 } else { split };
    assert!(
        j >= 1 && j <= n - 2,
        "split column {j} outside 1 ..= {} (phase A needs the straddler, \
         phase B needs at least one layer)",
        n - 2
    );
    j
}

/// Every layer family a row visits, in the order [`fam`] indexes them: the
/// `bp = None` family first, then `bp = Some(p)` for each frontier slot.
fn layer_families(tabs: &ChunkTables, j: usize) -> Vec<Layout> {
    std::iter::once(Layout::new(tabs, j, None))
        .chain((0..tabs.n).map(|p| Layout::new(tabs, j, Some(p))))
        .collect()
}

/// Slots a *pair* of unit buffers may hold under a RAM cap — the figure the
/// unit granularity is chosen against (see [`RunConfig::ram_cap`]).
fn cap_slots(ram_cap: u64, slot_bytes: usize) -> u64 {
    ram_cap / (2 * slot_bytes as u64)
}

/// The unit granularity a RAM cap buys.
#[derive(Clone, Copy, Debug)]
struct UnitPlan {
    /// Suffix keys a phase-A unit spans.
    suffix_keys: usize,
    /// Prefix buckets a phase-B unit spans.
    prefix_keys: usize,
    /// Slots the unit buffers have to hold: the largest unit either phase can
    /// present at that granularity.
    max_slots: u64,
}

/// Picks the largest granularity that fits `cap_slots`, so units are few and
/// their spans long.
///
/// Sized over *every* layer family the plan visits, not just the largest one
/// overall: where the blocked-candidate slot sits moves which chunks carry a
/// blocked block, and hence how the doubling falls across units.
fn unit_plan(layouts: &[Layout], cap_slots: u64) -> UnitPlan {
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
    let mut suffix_keys = layouts[0].dim;
    while suffix_keys > 2 && worst_suffix(suffix_keys) > cap_slots {
        suffix_keys /= 2;
    }
    let mut prefix_keys = layouts[0].np;
    while prefix_keys > 1 && worst_prefix(prefix_keys) > cap_slots {
        prefix_keys /= 2;
    }
    UnitPlan {
        suffix_keys,
        prefix_keys,
        max_slots: worst_suffix(suffix_keys).max(worst_prefix(prefix_keys)),
    }
}

/// What a run's shape is fixed to be before it touches the disk: the geometry
/// of the two array families, the unit granularity `--ram-cap` buys, and the
/// disk and RAM those imply.
///
/// `m2run --plan` prints it; [`run`] derives the same numbers from the same
/// code ([`split_column`], [`layer_families`], [`unit_plan`]), so a plan cannot
/// promise a shape the sweep will not take.
#[derive(Clone, Debug)]
pub struct RunPlan {
    pub problem: Problem,
    pub n_cells: usize,
    /// Vertices per side, `n_cells + 1`.
    pub n: usize,
    pub split: usize,
    pub ram_cap: u64,
    pub slot_bytes: usize,
    /// Prefix buckets, `1 << split`.
    pub np: usize,
    /// Suffix keys, `1 << (n - split)`.
    pub dim: usize,
    /// Slots in the `bp = None` family (`arr0.bin`).
    pub slots: u64,
    /// Slots in the `bp = Some(split)` family (`arr1.bin`).
    pub bp_slots: u64,
    pub suffix_unit_keys: usize,
    pub prefix_unit_keys: usize,
    /// Slots the unit buffers are sized for.
    pub max_unit_slots: u64,
    pub phases: usize,
    /// The pipeline and audit settings the resident estimate is taken at.
    pub overlap: bool,
    pub audits: bool,
    pub io_threads: usize,
}

impl RunPlan {
    /// Bytes the largest unit occupies in one buffer.
    pub fn unit_bytes(&self) -> u64 {
        self.max_unit_slots * self.slot_bytes as u64
    }

    /// Bytes the two array files hold at once: the run's disk floor.
    pub fn file_bytes(&self) -> u64 {
        (self.slots + self.bp_slots) * self.slot_bytes as u64
    }

    /// Bytes one pass writes, by [`manifest::expected_bytes_written`] — the
    /// same closed form `m3verify` checks the finished ledger against.
    pub fn bytes_written(&self) -> u64 {
        manifest::expected_bytes_written(self.n_cells, self.slots, self.bp_slots, self.slot_bytes)
    }

    /// Unit buffers resident at once: the two the sweep swaps between, the
    /// pipeline's third, and the audit's input and output snapshots
    /// ([`RunConfig::ram_cap`]).
    pub fn unit_buffers(&self) -> u64 {
        2 + u64::from(self.overlap) + if self.audits { 2 } else { 0 }
    }

    /// Resident bytes at the plan's settings: the unit buffers, the reader's
    /// per-thread staging slabs, the writer's staging slab and its one page
    /// carry per prefix bucket. Everything else the sweep holds is tables.
    pub fn resident_bytes(&self) -> u64 {
        self.unit_buffers() * self.unit_bytes()
            + self.io_threads as u64 * READ_SLAB_BYTES as u64
            + SLAB_BYTES as u64
            + self.np as u64 * WRITE_ALIGN
    }

    /// The `RunConfig::ram_cap` table's rule of thumb for the same settings:
    /// buffers of `ram_cap / 2` each, whatever the unit actually came out at.
    pub fn ram_cap_rule_bytes(&self) -> u64 {
        self.unit_buffers() * (self.ram_cap / 2)
    }

    /// Whether `ram_cap` really covers a pair of unit buffers. [`run`] asserts
    /// this; a plan prints it instead.
    pub fn fits_ram_cap(&self) -> bool {
        2 * self.unit_bytes() <= self.ram_cap
    }

    /// Prints the plan, one field a line, in `m2run`'s report style.
    pub fn print(&self) {
        let gb = |b: u64| b as f64 / 1e9;
        let n = self.n;
        println!("plan only        nothing created, nothing written");
        println!("problem          {}", self.problem.tag());
        println!("N                {} cells ({n}x{n} vertices)", self.n_cells);
        println!("split column     {}", self.split);
        println!("weight           {} B a slot", self.slot_bytes);
        println!(
            "ram-cap          {} B ({:.2} GB)",
            self.ram_cap,
            gb(self.ram_cap)
        );
        println!("prefix buckets   np = {}", self.np);
        println!("suffix keys      dim = {}", self.dim);
        println!(
            "array slots      {} ({:.2} GB at {} B) in arr0.bin, the bp = None family",
            self.slots,
            gb(self.slots * self.slot_bytes as u64),
            self.slot_bytes
        );
        println!(
            "bp array slots   {} ({:.2} GB) in arr1.bin, the bp = Some({}) family",
            self.bp_slots,
            gb(self.bp_slots * self.slot_bytes as u64),
            self.split
        );
        println!(
            "files            {} B ({:.2} GB, both arrays at once)",
            self.file_bytes(),
            gb(self.file_bytes())
        );
        println!(
            "unit shape       {} suffix keys / {} prefix keys, largest {} slots ({:.2} GB)",
            self.suffix_unit_keys,
            self.prefix_unit_keys,
            self.max_unit_slots,
            gb(self.unit_bytes())
        );
        println!(
            "resident est     {} B ({:.2} GB) = {} x largest unit ({}{}) + {} x 4 MiB read \
             slabs + 32 MiB write stage + np x 4 KiB page carries",
            self.resident_bytes(),
            gb(self.resident_bytes()),
            self.unit_buffers(),
            if self.overlap {
                "2 sweep + 1 pipeline"
            } else {
                "2 sweep"
            },
            if self.audits {
                " + 2 audit snapshots"
            } else {
                ""
            },
            self.io_threads
        );
        println!(
            "ram-cap rule     {} B ({:.2} GB) = {:.1}x ram-cap (RunConfig::ram_cap's table, \
             unit buffers at the cap)",
            self.ram_cap_rule_bytes(),
            gb(self.ram_cap_rule_bytes()),
            self.unit_buffers() as f64 / 2.0
        );
        println!(
            "bytes written    {} B ({:.2} TB) a pass, closed form {n} x ({} + {}) x {} B",
            self.bytes_written(),
            gb(self.bytes_written()) / 1000.0,
            self.slots,
            self.bp_slots,
            self.slot_bytes
        );
        println!("phases           {}", self.phases);
        if !self.fits_ram_cap() {
            println!(
                "WARNING          the smallest unit at split {} needs {} B for its unit \
                 buffers, over --ram-cap {} B: the real run asserts here",
                self.split,
                2 * self.unit_bytes(),
                self.ram_cap
            );
        }
    }
}

/// Sizes a run without creating a directory, a file or a thread pool: what
/// `m2run --plan` reports.
///
/// `slot_bytes` is the weight mode's width, via [`DiskWeight::tag_bytes`], so
/// no weight type is needed here.
pub fn plan(cfg: &RunConfig, slot_bytes: usize) -> RunPlan {
    assert!(cfg.n_cells >= 1, "the out-of-core driver needs N >= 1");
    assert!(slot_bytes > 0, "a slot needs a width");
    let n = cfg.n_cells + 1;
    let j = split_column(n, cfg.split);
    let tabs = ChunkTables::new(n, cfg.problem.h0());
    let layouts = layer_families(&tabs, j);
    let units = unit_plan(&layouts, cap_slots(cfg.ram_cap, slot_bytes));
    RunPlan {
        problem: cfg.problem,
        n_cells: cfg.n_cells,
        n,
        split: j,
        ram_cap: cfg.ram_cap,
        slot_bytes,
        np: layouts[0].np,
        dim: layouts[0].dim,
        slots: layouts[0].total,
        bp_slots: layouts[1 + j].total,
        suffix_unit_keys: units.suffix_keys,
        prefix_unit_keys: units.prefix_keys,
        max_unit_slots: units.max_slots,
        phases: 2 * n,
        overlap: cfg.overlap,
        audits: cfg.audit_rate > 0.0,
        io_threads: cfg.io_threads,
    }
}

/// Runs the out-of-core sweep for `a(cfg.n_cells)`.
pub fn run<W: DiskWeight>(cfg: &RunConfig, ctx: W::Ctx) -> RunOutcome<W> {
    let t_start = Instant::now();
    assert!(cfg.n_cells >= 1, "the out-of-core driver needs N >= 1");
    let n = cfg.n_cells + 1;
    let j = split_column(n, cfg.split);
    std::fs::create_dir_all(&cfg.dir).expect("run directory");

    let tabs = ChunkTables::new(n, cfg.problem.h0());
    let layouts = layer_families(&tabs, j);
    let lay_none = &layouts[0];
    let lay_bpj = &layouts[1 + j];

    // Unit granularity, from the same code `m2run --plan` reports.
    let cap = cap_slots(cfg.ram_cap, W::BYTES);
    let units = unit_plan(&layouts, cap);
    let (swidth, pwidth, need) = (units.suffix_keys, units.prefix_keys, units.max_slots);
    assert!(
        need <= cap,
        "--ram-cap {} B is too small: the smallest unit at split {j} needs {} B \
         for its unit buffers",
        cfg.ram_cap,
        need * 2 * W::BYTES as u64
    );

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(cfg.threads)
        .build()
        .expect("rayon pool");
    let ntasks = pool.current_num_threads() * 4;

    // A small second pool for the pipeline's writer.
    //
    // It cannot use the sweep's pool: an `install` from outside is queued behind
    // whatever compute is running, which is exactly the thing the overlap is
    // trying not to wait for. It cannot go single-threaded either — one slab is
    // an encode, a BLAKE3 pass and a `pwrite` in series, and at 32 MiB that CPU
    // half is comparable with the disk half, so a lone thread would cap the
    // stream well below the drive. Four to eight workers keep the CPU half off
    // the critical path at a few percent oversubscription. (The reader used to
    // share this pool; it has its own now — see [`SpanReader`] — because a
    // blocking `pread` holds a worker, and `io_threads` of them would leave the
    // writer nothing to run on.)
    let io_pool = cfg.overlap.then(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads((pool.current_num_threads() / 4).clamp(4, 8))
            .build()
            .expect("io pool")
    });
    // The read side has its own pool and its own slabs, sized by `io_threads`
    // rather than by the core count: its threads block on `pread` instead of
    // running (see [`SpanReader`]).
    let mut span_reader = SpanReader::new(cfg.io_threads);
    // The write side carries one partial page per prefix bucket, so that a
    // span's ragged ends do not cost the kernel a read-modify-write on a file
    // whose blocks already exist (see [`SpanWriter`]). `np` is `1 << j` in
    // every layer family, so one sizing covers the whole run.
    let mut span_writer = SpanWriter::new(lay_none.np);

    let plan = layer_plan(n, cfg.problem, Epilogue::Deferred);
    let rows = row_spans(&plan, n);
    let tag = W::mode_tag(ctx);

    let path0 = cfg.dir.join("arr0.bin");
    let path1 = cfg.dir.join("arr1.bin");
    let ckpt_path = cfg.dir.join("checkpoint.txt");
    let log_path = cfg.dir.join("run.log");
    let manifest_path = cfg.dir.join("manifest.txt");

    let mut state = Checkpoint {
        version: 2,
        tag: tag.clone(),
        problem: cfg.problem,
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
    let mut manifest: ManifestWriter;

    if cfg.resume {
        let got = Checkpoint::read(&ckpt_path)
            .expect("checkpoint missing or malformed (refusing to resume)");
        assert_eq!(got.tag, tag, "checkpoint arithmetic differs");
        assert_eq!(got.n_cells, cfg.n_cells, "checkpoint N differs");
        assert_eq!(got.split, j, "checkpoint split column differs");
        // The problem decides which state family the two array files hold, so a
        // resume under a different one would read them through the wrong index
        // and finish with a confident wrong answer. Both durable records are
        // checked, and both before a single array byte is read: the checkpoint,
        // which is only the resume cursor, and the manifest, which is the run's
        // own description of itself and the thing a verifier later reads.
        assert_eq!(
            got.problem,
            cfg.problem,
            "{} is a `{}` run; this one asks for --problem {}",
            ckpt_path.display(),
            got.problem.tag(),
            cfg.problem.tag()
        );
        let recorded = manifest_problem(&manifest_path);
        assert_eq!(
            recorded,
            cfg.problem,
            "{} records a `{}` run; this one asks for --problem {}",
            manifest_path.display(),
            recorded.tag(),
            cfg.problem.tag()
        );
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
        // completed phases. Record the upper bound so the endurance total on
        // record stays conservative rather than optimistic.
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
        manifest = ManifestWriter::append_to(&manifest_path)
            .unwrap_or_else(|e| panic!("refusing to resume onto a damaged manifest: {e}"));
        manifest.append(
            "resume",
            &[
                ("phases_done", state.phases_done.to_string()),
                ("chain", hex(&state.chain)),
                ("array", hex(&state.array)),
                ("bytes_written", state.bytes_written.to_string()),
                ("unledgered", state.unledgered.to_string()),
                // A resume under a different binary must leave a trace.
                ("code", manifest::code_version().replace(' ', "+")),
            ],
        );
    } else {
        let f0 = File::create(&path0).expect("create arr0");
        f0.set_len(lay_none.total * W::BYTES as u64)
            .expect("size arr0");
        let seed = initial_state(cfg.problem);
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
                 suffix-unit={swidth} prefix-unit={pwidth} threads={} ram-cap={} \
                 overlap={} io-threads={} write-pool={}",
                cfg.n_cells,
                lay_none.total,
                lay_bpj.total,
                pool.current_num_threads(),
                cfg.ram_cap,
                cfg.overlap,
                span_reader.threads(),
                io_pool.as_ref().map_or(0, |p| p.current_num_threads())
            ),
        );
        // The manifest header is the run's self-description: everything a
        // verifier needs to know what it is checking, and nothing
        // prime-dependent or timed.
        manifest = ManifestWriter::create(&manifest_path);
        manifest.append(
            "run",
            &[
                ("n_cells", cfg.n_cells.to_string()),
                ("n", n.to_string()),
                ("problem", cfg.problem.tag().to_string()),
                ("split", j.to_string()),
                ("weight", tag.clone()),
                ("slot_bytes", W::BYTES.to_string()),
                ("slots", lay_none.total.to_string()),
                ("bp_slots", lay_bpj.total.to_string()),
                ("epilogue", "deferred".to_string()),
                ("seed_array", hex(&state.array)),
                // Shortest round-tripping form, not a fixed number of decimals:
                // a verifier recomputes the audit sample from this field, and a
                // rate that came back as a different `f64` would draw a
                // different sample and fail a clean run.
                ("audit_rate", format!("{:?}", cfg.audit_rate)),
                ("audit_seed", cfg.audit_seed.to_string()),
                ("verify_reads", cfg.verify_reads.to_string()),
                (
                    "fault",
                    cfg.fault
                        .map_or("none".to_string(), |f| format!("{f:?}"))
                        .replace(' ', ""),
                ),
                ("code", manifest::code_version().replace(' ', "+")),
            ],
        );
    }

    let mut bufs: (Vec<W>, Vec<W>) = (
        vec![W::default(); need as usize],
        vec![W::default(); need as usize],
    );
    // The pipeline's third unit buffer, not allocated when the overlap is off,
    // so `--no-overlap` is the old footprint exactly. There is no second
    // staging slab: the writer takes the one `stage` above, which the reader no
    // longer shares now that it stages on its own per-thread slabs.
    let mut spare: Vec<W> = if cfg.overlap {
        vec![W::default(); need as usize]
    } else {
        Vec::new()
    };
    let mut off_in: Vec<u64> = Vec::new();
    let mut off_out: Vec<u64> = Vec::new();
    let mut scratch = LayerScratch::default();
    let mut max_unit_slots = 0u64;

    // Spot-check state.
    //
    // MEMORY BUDGET, and it is not what `--ram-cap` says: the two snapshots
    // grow to the largest *audited* unit's input and output, so with auditing
    // on the resident buffers reach `2x --ram-cap` serial and `2.5x` with the
    // overlap pipeline (see `RunConfig::ram_cap`). They are not allocated at
    // all at rate 0; size a machine for that multiple whenever audits are on.
    let audited_on = cfg.audit_rate > 0.0;
    let audit_always = cfg.audit_rate >= 1.0;
    let audit_cut = audit_cut_of(cfg.audit_rate);
    let mut in_snap: Vec<W> = Vec::new();
    let mut out_snap: Vec<W> = Vec::new();
    let mut audited_units = 0u64;
    let mut total_units = 0u64;
    let mut audit_secs = 0.0f64;
    let mut run_read_secs = 0.0f64;
    let mut run_compute_secs = 0.0f64;
    let mut run_write_secs = 0.0f64;
    let mut run_stall_secs = 0.0f64;
    let mut fault_armed = cfg.fault == Some(Fault::AuditReplay);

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
        let lay_first = fam(&layouts, layers[0].bp_in);
        let lay_last = fam(&layouts, layers[layers.len() - 1].bp_out);
        let fin = File::open(fin_path).expect("open input array");
        // `is_a` is exactly the unit shape built below: phase A's units are
        // suffix windows, one short span per prefix bucket, and phase B's are
        // whole prefix buckets, one contiguous span each.
        advise_input_reads(&fin, is_a);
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
        let mut in_hashers: Vec<blake3::Hasher> =
            (0..lay_first.np).map(|_| blake3::Hasher::new()).collect();
        let expect_in = state.array;
        let mut rng = audit_stream(cfg.audit_seed, ph);
        let t_phase = Instant::now();
        let mut phase_trans = 0u64;
        let mut phase_read = 0u64;
        let mut phase_written = 0u64;
        let mut phase_audited = 0u64;
        let mut complete = W::default();

        // Both unit loops below run the *same* per-unit work in the *same*
        // order — [`read_unit`], then the compute closure, then [`write_unit`],
        // units in index order — and differ only in which thread of control
        // each stage runs on. That is why the pipeline is bit-identical to the
        // serial loop: the array a unit computes from is the array it was
        // read into, the audit sampler sees the same stream of draws, and each
        // prefix bucket's bytes still reach its hasher in canonical `(P, S)`
        // order.
        let mut units_done = 0usize;
        let mut read_secs = 0.0f64;
        let mut compute_secs = 0.0f64;
        let mut write_secs = 0.0f64;
        let mut stall_secs = 0.0f64;

        // One unit through the whole phase: everything order-dependent — the
        // audit draw, the input snapshot, the replay — lives here, and the
        // compute stage is a single thread of control in both shapes, so the
        // draws are taken in unit order either way.
        let mut do_compute =
            |ui: usize, unit: Unit, cur: Vec<W>, alt: Vec<W>| -> (Vec<W>, Vec<W>) {
                let mut pair = (cur, alt);
                let slots = local_offsets(&tabs, lay_first, unit, &mut off_in) as usize;

                // The audit draw and the input snapshot both happen *before*
                // the first execution, so the two executions provably start
                // from identical bytes.
                let audit = audited_on && (audit_always || rng.next_u64() < audit_cut);
                if audit {
                    in_snap.clear();
                    in_snap.extend_from_slice(&pair.0[..slots]);
                }

                let (acc, trans, out_slots) = run_unit(
                    &tabs,
                    &layouts,
                    &layers,
                    n,
                    j,
                    unit,
                    &mut pair,
                    &mut off_in,
                    &mut off_out,
                    ctx,
                    ntasks,
                    &mut scratch,
                );
                complete.add_assign(&acc, ctx);
                phase_trans += trans;

                if audit {
                    let t_audit = Instant::now();
                    out_snap.clear();
                    out_snap.extend_from_slice(&pair.0[..out_slots]);
                    pair.0[..slots].copy_from_slice(&in_snap);
                    local_offsets(&tabs, lay_first, unit, &mut off_in);
                    let (_, _, again) = run_unit(
                        &tabs,
                        &layouts,
                        &layers,
                        n,
                        j,
                        unit,
                        &mut pair,
                        &mut off_in,
                        &mut off_out,
                        ctx,
                        ntasks,
                        &mut scratch,
                    );
                    assert_eq!(again, out_slots, "a replayed unit changed shape");
                    if fault_armed {
                        // Test hook: a transient fault in the second execution.
                        fault_armed = false;
                        let at = out_slots / 2;
                        let one = W::one(ctx);
                        pair.0[at].add_assign(&one, ctx);
                    }
                    if let Some(k) = first_difference(&pair.0[..out_slots], &out_snap) {
                        panic!(
                            "AUDIT FAILURE: phase {ph} (row {row} {}), unit {ui} of {} \
                             {unit:?} recomputed differently at local slot {k} of \
                             {out_slots}: first pass {}, second pass {}. The two runs \
                             started from identical input bytes, so this is a compute \
                             fault, not a schedule bug. Nothing from this phase has \
                             been committed.",
                            if is_a { "A" } else { "B" },
                            units.len(),
                            out_snap[k],
                            pair.0[k]
                        );
                    }
                    phase_audited += 1;
                    audit_secs += t_audit.elapsed().as_secs_f64();
                }
                pair
            };

        if cfg.overlap {
            // Two unit buffers circulate (at any instant one is being filled
            // or drained while the other waits) plus the compute stage's own
            // scratch buffer, which never leaves it. The reader takes the next
            // free buffer only after the writer has released one, so the depth
            // is exactly one unit each side and the resident bound is 3 units
            // rather than 2.
            let iop = io_pool.as_ref().expect("overlap needs the I/O pool");
            pool.install(|| {
                std::thread::scope(|sc| {
                    let (free_tx, free_rx) = mpsc::channel::<Vec<W>>();
                    let (fill_tx, fill_rx) = mpsc::channel::<(Unit, Vec<W>)>();
                    let (done_tx, done_rx) = mpsc::channel::<(Unit, Vec<W>)>();
                    free_tx
                        .send(std::mem::take(&mut bufs.0))
                        .expect("free queue");
                    free_tx
                        .send(std::mem::take(&mut spare))
                        .expect("free queue");
                    let mut scratch_buf = std::mem::take(&mut bufs.1);

                    let verify = cfg.verify_reads;
                    let in_h = &mut in_hashers;
                    let out_h = &mut hashers;
                    let read_io = &mut span_reader;
                    let write_io = &mut span_writer;
                    let stage_w = &mut stage;
                    let (fin_r, fout_r, tabs_r, units_r) = (&fin, &fout, &tabs, &units);

                    // The reader hashes what it actually read, in the order it
                    // read it, so the read-back digest still covers every byte
                    // the phase consumed however the stages interleave.
                    let reader = sc.spawn(move || {
                        let mut off: Vec<u64> = Vec::new();
                        let (mut bytes, mut secs, mut top) = (0u64, 0.0f64, 0u64);
                        for &unit in units_r.iter() {
                            let Ok(mut buf) = free_rx.recv() else { break };
                            let t = Instant::now();
                            let (slots, got) = read_io.read_unit(
                                tabs_r,
                                lay_first,
                                unit,
                                fin_r,
                                &mut buf,
                                &mut off,
                                ctx,
                                verify.then_some(&mut in_h[..]),
                            );
                            secs += t.elapsed().as_secs_f64();
                            bytes += got;
                            top = top.max(slots as u64);
                            if fill_tx.send((unit, buf)).is_err() {
                                break;
                            }
                        }
                        // The receiver goes home with the result: the buffers
                        // the writer recycles are queued on it, and the phase
                        // loop must have them back rather than reallocate.
                        (free_rx, bytes, secs, top)
                    });

                    // One writer thread, so the per-bucket hashing stays in
                    // canonical `(P, S)` order by construction: the units reach
                    // it in the order the compute stage finished them, which is
                    // the order it started them.
                    let writer = sc.spawn(move || {
                        let mut off: Vec<u64> = Vec::new();
                        let (mut bytes, mut secs) = (0u64, 0.0f64);
                        while let Ok((unit, buf)) = done_rx.recv() {
                            let t = Instant::now();
                            bytes += iop.install(|| {
                                write_io.write_unit(
                                    tabs_r,
                                    lay_last,
                                    unit,
                                    fout_r,
                                    &buf,
                                    &mut off,
                                    stage_w,
                                    &mut out_h[..],
                                )
                            });
                            secs += t.elapsed().as_secs_f64();
                            // Released only once its bytes are in the kernel,
                            // so no unit's output is overwritten by the next
                            // unit's input.
                            let _ = free_tx.send(buf);
                        }
                        (bytes, secs)
                    });

                    let mut ui = 0usize;
                    loop {
                        let t_wait = Instant::now();
                        let Ok((unit, buf)) = fill_rx.recv() else {
                            break;
                        };
                        stall_secs += t_wait.elapsed().as_secs_f64();
                        let t_compute = Instant::now();
                        let (out, alt) = do_compute(ui, unit, buf, scratch_buf);
                        compute_secs += t_compute.elapsed().as_secs_f64();
                        scratch_buf = alt;
                        units_done += 1;
                        ui += 1;
                        if done_tx.send((unit, out)).is_err() {
                            break;
                        }
                    }
                    // Closing the queue is what ends the writer.
                    drop(done_tx);

                    let (free_rx, rbytes, rsecs, rtop) = match reader.join() {
                        Ok(v) => v,
                        Err(e) => std::panic::resume_unwind(e),
                    };
                    let (wbytes, wsecs) = match writer.join() {
                        Ok(v) => v,
                        Err(e) => std::panic::resume_unwind(e),
                    };
                    phase_read += rbytes;
                    phase_written += wbytes;
                    read_secs += rsecs;
                    write_secs += wsecs;
                    max_unit_slots = max_unit_slots.max(rtop);

                    let mut back: Vec<Vec<W>> = free_rx.try_iter().collect();
                    assert_eq!(back.len(), 2, "the pipeline lost a unit buffer");
                    bufs.0 = back.pop().expect("unit buffer");
                    spare = back.pop().expect("unit buffer");
                    bufs.1 = scratch_buf;
                });
            });
        } else {
            pool.install(|| {
                let mut off_r: Vec<u64> = Vec::new();
                let mut off_w: Vec<u64> = Vec::new();
                for (ui, &unit) in units.iter().enumerate() {
                    let t_read = Instant::now();
                    let (slots, got) = span_reader.read_unit(
                        &tabs,
                        lay_first,
                        unit,
                        &fin,
                        &mut bufs.0,
                        &mut off_r,
                        ctx,
                        cfg.verify_reads.then_some(&mut in_hashers[..]),
                    );
                    read_secs += t_read.elapsed().as_secs_f64();
                    phase_read += got;
                    max_unit_slots = max_unit_slots.max(slots as u64);

                    let t_compute = Instant::now();
                    let (out, alt) = do_compute(
                        ui,
                        unit,
                        std::mem::take(&mut bufs.0),
                        std::mem::take(&mut bufs.1),
                    );
                    compute_secs += t_compute.elapsed().as_secs_f64();
                    bufs.1 = alt;

                    let t_write = Instant::now();
                    phase_written += span_writer.write_unit(
                        &tabs,
                        lay_last,
                        unit,
                        &fout,
                        &out,
                        &mut off_w,
                        &mut stage,
                        &mut hashers[..],
                    );
                    write_secs += t_write.elapsed().as_secs_f64();
                    bufs.0 = out;
                    units_done += 1;
                }
            });
        }
        assert_eq!(
            units_done,
            units.len(),
            "phase {ph} took {units_done} of its {} units through the pipeline",
            units.len()
        );

        // The page carries go out here, on this thread, with the writer joined
        // and nothing else touching the file. It has to be before the `fsync`
        // and the commitment below, and it is also before the read-back check,
        // which changes nothing: the unaligned writer had already put these
        // bytes in the page cache by this point too, and a phase is committed
        // by its checkpoint, not by its output file.
        let t_flush = Instant::now();
        span_writer.flush(&fout);
        write_secs += t_flush.elapsed().as_secs_f64();

        // The input the phase actually consumed must be the array the phase
        // that wrote it committed to. This is the only check that sees bit rot
        // *between* a write and the read that follows it — the write-side chain
        // binds what left RAM, not what came back off the platter. It fires at
        // the end of the phase, which is the earliest point at which a phase-A
        // prefix bucket has been read in full, and always before anything is
        // committed.
        if cfg.verify_reads {
            let got = chain_buckets(&in_hashers);
            assert_eq!(
                hex(&got),
                hex(&expect_in),
                "INTEGRITY FAILURE: phase {ph} read {} as digest {} but the phase \
                 that wrote it committed to {}. The file changed on disk between \
                 the two. Nothing from this phase has been committed.",
                fin_path.display(),
                hex(&got),
                hex(&expect_in)
            );
        }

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
        audited_units += phase_audited;
        total_units += units.len() as u64;
        run_read_secs += read_secs;
        run_compute_secs += compute_secs;
        run_write_secs += write_secs;
        run_stall_secs += stall_secs;
        // The manifest line goes down before the checkpoint, so a crash between
        // the two leaves a manifest that records one *more* phase than the
        // checkpoint — a state the resume path handles by redoing that phase
        // and that `manifest::verify` reads as a legitimate rewind. The other
        // order would leave a gap no verifier could bridge.
        manifest.append(
            "phase",
            &[
                ("index", ph.to_string()),
                ("kind", if is_a { "A" } else { "B" }.to_string()),
                ("row", row.to_string()),
                ("array", hex(&phase_hash)),
                ("written", phase_written.to_string()),
                ("units", units.len().to_string()),
                ("audited", phase_audited.to_string()),
                ("chain", hex(&state.chain)),
            ],
        );
        state.write(&ckpt_path);

        if cfg.fault == Some(Fault::WrittenBit { phase: ph }) {
            let slot = flip_one_slot_bit::<W>(fout_path, lay_last.total, lay_last.total / 2, ctx);
            log_line(
                &log_path,
                &format!(
                    "FAULT INJECTED: flipped bit 0 of slot {slot} in {} after phase {ph} \
                     was committed",
                    fout_path.display()
                ),
            );
        }

        let secs = t_phase.elapsed().as_secs_f64();
        let line = format!(
            "phase {ph}/{total_phases} row {row} {} units {} layers {}/{} secs {secs:.2} \
             read-s {read_secs:.2} compute-s {compute_secs:.2} write-s {write_secs:.2} \
             stall-s {stall_secs:.2} \
             trans {phase_trans} trans/s {:.3e} read {} written {} cum-written {} \
             audited {phase_audited} phase-hash {} chain {}",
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
        let target = deferred_target(cfg.problem, n);
        Some(read_slot::<W>(&path0, lay_none, &tabs, j, target, ctx))
    } else {
        None
    };
    if state.phases_done == total_phases {
        // The run commitment: the last line of the manifest, and the only place
        // the residue is written down next to the chain that produced it.
        manifest.append(
            "final",
            &[
                ("phases", state.phases_done.to_string()),
                ("run_chain", hex(&state.chain)),
                ("final_array", hex(&state.array)),
                ("bytes_written", state.bytes_written.to_string()),
                ("bytes_read", state.bytes_read.to_string()),
                ("unledgered", state.unledgered.to_string()),
                ("units", total_units.to_string()),
                ("audited", audited_units.to_string()),
                ("arrays_kept", cfg.keep.to_string()),
                (
                    "residue",
                    answer.as_ref().map_or("none".into(), |a| a.to_string()),
                ),
            ],
        );
    }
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
        units: total_units,
        audited_units,
        audit_secs,
        read_secs: run_read_secs,
        compute_secs: run_compute_secs,
        write_secs: run_write_secs,
        stall_secs: run_stall_secs,
        overlap: cfg.overlap,
        manifest: manifest_path,
        manifest_mac: manifest.mac(),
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
    let tabs = ChunkTables::new(n, cfg.problem.h0());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weight::Prime32;

    /// A span longer than the reader's staging slab is read in several passes,
    /// and must come out as if it had been one: same slots, same bucket digest.
    ///
    /// The slab is 4 MiB in a real run and a bucket's share of a unit can exceed
    /// that (5.5 MB at the `a(25)` settings), so this is the production path,
    /// not an edge case. It is also the one place the digest could silently
    /// depend on the staging size, which would make the read-back check a
    /// function of `--io-threads` rather than of the array.
    #[test]
    fn a_span_longer_than_its_slab_reads_as_one_stream() {
        let ctx = Prime32::from_schedule(0);
        let slots = 1000usize;
        // A few slots of lead-in, so the span starts at a non-zero file offset
        // exactly as a prefix bucket does.
        let head = 7usize;
        let bw = Mp32::BYTES;
        let mut raw = vec![0u8; (head + slots) * bw];
        let want: Vec<Mp32> = (0..slots)
            .map(|i| {
                let v = (i as u64 * 2_654_435_761) % u64::from(ctx.value());
                Mp32::from_reduced(v as u32)
            })
            .collect();
        for (i, w) in want.iter().enumerate() {
            w.write_le(&mut raw[(head + i) * bw..(head + i + 1) * bw]);
        }
        let path = std::env::temp_dir().join(format!("m2disk-span-{}", std::process::id()));
        std::fs::write(&path, &raw).expect("scratch array");
        let f = File::open(&path).expect("open scratch array");

        let mut one_pass = blake3::Hasher::new();
        one_pass.update(&raw[head * bw..]);

        // 1 slot: 1000 passes. 999: two uneven ones. 1000: exact. 4096: one.
        for slab in [1usize, 999, 1000, 4096] {
            let mut stage = vec![0u8; slab * bw];
            let mut got = vec![Mp32::default(); slots];
            let mut h = blake3::Hasher::new();
            let bytes = read_span(
                &f,
                (head * bw) as u64,
                &mut got,
                &mut stage,
                ctx,
                Some(&mut h),
            );
            assert_eq!(bytes, (slots * bw) as u64, "slab of {slab} slots");
            assert_eq!(got, want, "slab of {slab} slots decoded differently");
            assert_eq!(
                h.finalize(),
                one_pass.finalize(),
                "slab of {slab} slots hashed differently"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Feeds one phase's worth of spans to a [`SpanWriter`] and returns the
    /// file it produced, the per-bucket digests and the writer itself.
    ///
    /// `starts` is a synthetic layout — `starts[p] .. starts[p + 1]` is prefix
    /// bucket `p` — and `spans[p]` its span lengths in slots, which must tile
    /// the bucket exactly, as [`Layout::span_len`] guarantees they do. `by_unit`
    /// delivers them the way a phase-A unit loop does (span `k` of every bucket,
    /// then span `k + 1` of every bucket) rather than bucket by bucket, which is
    /// phase B's order.
    fn drive_writer(
        spans: &[Vec<usize>],
        starts: &[u64],
        stage_slots: usize,
        by_unit: bool,
    ) -> (Vec<u8>, Vec<[u8; 32]>, SpanWriter) {
        let bw = Mp32::BYTES;
        let np = spans.len();
        let total = starts[np];
        // A per-call name: the tests below run concurrently and more than one
        // of them drives the same shape.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "m2disk-carry-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("scratch array");
        f.set_len(total).expect("size scratch array");

        let value = |p: usize, k: usize, i: usize| {
            let v = (p as u64 * 1_000_003 + k as u64 * 7919 + i as u64) % 4_294_967_291;
            Mp32::from_reduced((v % 65_521) as u32)
        };
        let mut stage = vec![0u8; WRITE_ALIGN as usize + stage_slots * bw];
        let mut w = SpanWriter::new(np);
        let mut hashers: Vec<blake3::Hasher> = (0..np).map(|_| blake3::Hasher::new()).collect();
        let depth = spans.iter().map(Vec::len).max().unwrap_or(0);
        let order: Vec<(usize, usize)> = if by_unit {
            (0..depth)
                .flat_map(|k| (0..np).map(move |p| (p, k)))
                .collect()
        } else {
            (0..np)
                .flat_map(|p| (0..depth).map(move |k| (p, k)))
                .collect()
        };
        for (p, k) in order {
            let Some(&len) = spans[p].get(k) else {
                continue;
            };
            if len == 0 {
                continue;
            }
            let off = starts[p] + (spans[p][..k].iter().sum::<usize>() * bw) as u64;
            let payload: Vec<Mp32> = (0..len).map(|i| value(p, k, i)).collect();
            w.write_span(&f, p, off, &payload, &mut stage, &mut hashers[p]);
        }
        w.flush(&f);

        let got = std::fs::read(&path).expect("read back");
        let _ = std::fs::remove_file(&path);
        let digests = hashers
            .iter()
            .map(|h| *h.finalize().as_bytes())
            .collect::<Vec<_>>();
        (got, digests, w)
    }

    /// A synthetic phase that hits every shape a span can have: shorter than a
    /// page, ending exactly on a page boundary, empty, spanning many staging
    /// slabs, in a bucket that starts mid-page, and a bucket with nothing in it
    /// at all.
    ///
    /// Slot counts in slots of 4 bytes, so a page is 1024 of them.
    fn edge_case_phase() -> (Vec<Vec<usize>>, Vec<u64>) {
        let spans = vec![
            // Three spans well under a page, the third landing the bucket
            // exactly on the 4096 B boundary, then one of several pages.
            vec![100, 1, 923, 4096],
            // An empty span between two live ones.
            vec![7, 0, 1000, 13],
            // A bucket that starts mid-page.
            vec![2000, 5],
            // A bucket with no bytes at all.
            vec![0, 0],
        ];
        let bw = Mp32::BYTES as u64;
        let mut starts = vec![0u64];
        for s in &spans {
            let last = *starts.last().expect("seeded");
            starts.push(last + s.iter().sum::<usize>() as u64 * bw);
        }
        (spans, starts)
    }

    /// The carry must not move a byte: the file, and every bucket digest, are
    /// what a span-at-a-time writer produced, whichever order the units deliver
    /// the spans in and however small the staging slab is.
    #[test]
    fn the_page_carry_writes_the_file_a_span_at_a_time_writer_would() {
        let (spans, starts) = edge_case_phase();
        let (want, want_digests, _) = drive_writer(&spans, &starts, 1 << 16, true);
        assert_eq!(want.len() as u64, *starts.last().expect("sentinel"));
        // One slot at a time is the multi-slab path at its most extreme: every
        // span is staged in as many passes as it has slots.
        for stage_slots in [1usize, 7, 1024, 1 << 16] {
            for by_unit in [true, false] {
                let (got, digests, w) = drive_writer(&spans, &starts, stage_slots, by_unit);
                let at = got.iter().zip(&want).position(|(a, b)| a != b);
                assert_eq!(
                    (at, got.len()),
                    (None, want.len()),
                    "slab {stage_slots} slots, by_unit {by_unit}: first differing byte"
                );
                assert_eq!(
                    digests, want_digests,
                    "slab {stage_slots} slots, by_unit {by_unit}: bucket digests"
                );
                assert_eq!(w.staged, w.written, "slab {stage_slots}: byte ledger");
                assert!(
                    w.carry.iter().all(|c| c.buf.is_empty()),
                    "slab {stage_slots}: a carry survived the flush"
                );
            }
        }
    }

    /// The point of the exercise: a bucket pays at most two partial-page writes
    /// per phase (its head page and whatever the flush is left holding),
    /// against two per *span* before, and a bucket with no bytes pays none.
    #[test]
    fn a_bucket_writes_off_a_page_boundary_at_most_twice_a_phase() {
        let (spans, starts) = edge_case_phase();
        let (_, _, w) = drive_writer(&spans, &starts, 1 << 16, true);
        // Buckets 0 and 1 start on a page boundary, bucket 2 does not, bucket 3
        // is empty: one head write off a boundary, and three flushes.
        assert_eq!(w.unaligned, 1, "writes starting off a page boundary");
        let spanned: u64 = spans
            .iter()
            .map(|s| s.iter().filter(|&&l| l > 0).count() as u64)
            .sum();
        assert!(
            w.writes < spanned,
            "{} writes for {spanned} spans: the carry saved nothing",
            w.writes
        );
    }

    /// The carry is only sound because a bucket's spans are one ascending
    /// contiguous run. A schedule that broke that has to stop the run rather
    /// than write the carry to the wrong place.
    #[test]
    #[should_panic(expected = "do not abut its next span")]
    fn a_gap_between_two_spans_of_one_bucket_is_fatal() {
        let path = std::env::temp_dir().join(format!("m2disk-gap-{}", std::process::id()));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("scratch array");
        f.set_len(1 << 12).expect("size scratch array");
        let mut stage = vec![0u8; WRITE_ALIGN as usize + (1 << 12)];
        let mut w = SpanWriter::new(1);
        let mut h = blake3::Hasher::new();
        let payload = vec![Mp32::default(); 100];
        w.write_span(&f, 0, 0, &payload, &mut stage, &mut h);
        // 400 B are carried; a next span that starts a slot past them is a
        // schedule bug, not something to write around.
        w.write_span(&f, 0, 404, &payload, &mut stage, &mut h);
    }

    /// One reader thread builds no pool and one slab; more build both.
    #[test]
    fn the_reader_allocates_one_slab_per_thread() {
        let one = SpanReader::new(1);
        assert!(one.pool.is_none(), "one thread must not spawn a pool");
        assert_eq!(one.threads(), 1);
        let many = SpanReader::new(16);
        assert_eq!(many.threads(), 16);
        assert_eq!(
            many.pool
                .as_ref()
                .map(rayon::ThreadPool::current_num_threads),
            Some(16)
        );
        assert!(many.stages.iter().all(|s| s.len() == READ_SLAB_BYTES));
    }
}

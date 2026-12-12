//! Second, independent implementation of the Hamiltonian counts on the `w x w`
//! vertex grid, ported from `tools/ham_reference.py`.
//!
//! The project rule is that two implementations agree before a value is
//! trusted, so independence from [`engine_rs::engine2`] is the point of this
//! file: its own transition rules (plug slots that name a partner *index*, not
//! Iwashita mate codes), its own state encoding, and a hash map instead of a
//! ranked flat array. Nothing is shared but the weight types.
//!
//! The DP is broken-profile (plug): vertices are visited in row-major order and
//! the state is the `w + 1` dangling half-edges cut by the boundary between the
//! visited and unvisited vertices. Slot `c` holds the plug entering column `c`
//! from above, slot `c + 1` the plug entering it from the left; a slot is
//! [`EMPTY`], [`TERM`] (an open end whose component already carries a degree-1
//! endpoint) or the index of the slot at the other end of its open component.
//!
//! ```text
//! hamref <cycle|corner|free> <w> [--mod P] [--mod-schedule I]
//! ```
//!
//! - `cycle`  every vertex has degree 2 (A003763),
//! - `corner` degree 1 at `(0, 0)` and `(w - 1, w - 1)`, else 2 (A001184),
//! - `free`   exactly two degree-1 vertices, anywhere (A096969 / 2, undirected).
//!
//! Without a modulus the count is exact ([`U256`]). `--mod-schedule I` takes
//! entry `I` of [`engine_rs::prime_schedule`], which is how a residue here is
//! compared with the main engine's: a `packed2` pass `I` covers schedule
//! entries `2I` (lane 0) and `2I + 1` (lane 1).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use engine_rs::{Mp32, Prime32, U256, Weight};
use rustc_hash::FxBuildHasher;

/// Vertices per side. `w + 1` slots of 5 bits each must fit a `u128`.
const MAX_W: usize = 24;
const MAX_SLOTS: usize = MAX_W + 1;

/// No half-edge crosses the boundary in this slot.
const EMPTY: u8 = 0;
/// An open end whose component already carries a degree-1 endpoint.
const TERM: u8 = 1;
/// Slot value of "open end partnered with slot 0"; slot `j` is `PARTNER + j`.
const PARTNER: u8 = 2;

const fn partner(slot: usize) -> u8 {
    PARTNER + slot as u8
}

const fn partner_slot(value: u8) -> usize {
    (value - PARTNER) as usize
}

/// A boundary state: 5 bits per slot, slot `i` at bits `5i`.
///
/// Held as bytes rather than a `u128` field on purpose. A `u128` would give the
/// key 16-byte alignment and pad a `(key, count)` map entry to 32 bytes; at
/// byte alignment the pair is 20 bytes, which with hashbrown's control byte and
/// its 7/8 load factor is 24 bytes per live state. That is the budget the
/// `w = 23` corner run has to live inside.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; 16]);

impl Key {
    const ZERO: Key = Key([0; 16]);

    fn bits(self) -> u128 {
        u128::from_le_bytes(self.0)
    }

    fn decode(self, out: &mut [u8]) {
        let mut bits = self.bits();
        for slot in out.iter_mut() {
            *slot = (bits & 0x1f) as u8;
            bits >>= 5;
        }
    }

    fn encode(state: &[u8]) -> Key {
        let mut bits = 0u128;
        for (i, &v) in state.iter().enumerate() {
            bits |= u128::from(v) << (5 * i);
        }
        Key(bits.to_le_bytes())
    }

    /// The same state as the next row sees it: every slot moves up by one, and
    /// so does every partner index. The new slot 0 is the left plug of column
    /// 0, which is always empty. The dropped last slot is empty too — the last
    /// column has no right plug.
    fn encode_shifted(state: &[u8]) -> Key {
        let (&last, head) = state.split_last().expect("non-empty state");
        debug_assert_eq!(last, EMPTY, "the last column cannot carry a right plug");
        let mut bits = 0u128;
        for (i, &v) in head.iter().enumerate() {
            let moved = if v >= PARTNER { v + 1 } else { v };
            bits |= u128::from(moved) << (5 * (i + 1));
        }
        Key(bits.to_le_bytes())
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let bits = self.bits();
        state.write_u64(bits as u64);
        state.write_u64((bits >> 64) as u64);
    }
}

type Map<W> = HashMap<Key, W, FxBuildHasher>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Variant {
    Cycle,
    Corner,
    Free,
}

impl Variant {
    fn name(self) -> &'static str {
        match self {
            Variant::Cycle => "cycle",
            Variant::Corner => "corner",
            Variant::Free => "free",
        }
    }

    fn parse(name: &str) -> Option<Variant> {
        match name {
            "cycle" => Some(Variant::Cycle),
            "corner" => Some(Variant::Corner),
            "free" => Some(Variant::Free),
            _ => None,
        }
    }

    /// The degrees the vertex at `(r, c)` is allowed to end up with.
    fn degrees(self, r: usize, c: usize, w: usize) -> &'static [usize] {
        match self {
            Variant::Cycle => &[2],
            Variant::Corner => {
                if (r == 0 && c == 0) || (r + 1 == w && c + 1 == w) {
                    &[1]
                } else {
                    &[2]
                }
            }
            Variant::Free => &[1, 2],
        }
    }
}

/// What a transition did to the component structure.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Ordinary: the state carries on.
    Open,
    /// The two ends joined were partners, so a closed cycle fell out.
    CycleClosed,
    /// Both ends of a component are now degree-1 endpoints.
    PathClosed,
}

/// Processes the vertex whose up plug is `p[c]` and left plug is `p[c + 1]`,
/// writing the resulting state into `q`. `None` if the move is illegal.
fn apply_vertex(p: &[u8], c: usize, out_down: bool, out_right: bool, q: &mut [u8]) -> Option<Kind> {
    let (l, u) = (p[c], p[c + 1]);
    q.copy_from_slice(p);
    q[c] = EMPTY;
    q[c + 1] = EMPTY;
    let nin = usize::from(l != EMPTY) + usize::from(u != EMPTY);
    let nout = usize::from(out_down) + usize::from(out_right);

    if nin == 0 {
        match nout {
            2 => {
                q[c] = partner(c + 1);
                q[c + 1] = partner(c);
            }
            1 => q[if out_down { c } else { c + 1 }] = TERM,
            // Degree 0: the vertex would be left unvisited.
            _ => return None,
        }
        return Some(Kind::Open);
    }

    if nin == 1 {
        let e = if l != EMPTY { l } else { u };
        match nout {
            1 => {
                let dst = if out_down { c } else { c + 1 };
                q[dst] = e;
                if e >= PARTNER {
                    q[partner_slot(e)] = partner(dst);
                }
                Some(Kind::Open)
            }
            0 => {
                if e == TERM {
                    // This vertex is the second degree-1 end of its component.
                    return Some(Kind::PathClosed);
                }
                q[partner_slot(e)] = TERM;
                Some(Kind::Open)
            }
            // Degree 3.
            _ => None,
        }
    } else {
        if nout != 0 {
            // Degree 3 or 4.
            return None;
        }
        if l == TERM && u == TERM {
            return Some(Kind::PathClosed);
        }
        if l >= PARTNER && partner_slot(l) == c + 1 {
            // The two plugs were the ends of one open component.
            return Some(Kind::CycleClosed);
        }
        if l == TERM {
            q[partner_slot(u)] = TERM;
        } else if u == TERM {
            q[partner_slot(l)] = TERM;
        } else {
            q[partner_slot(l)] = u;
            q[partner_slot(u)] = l;
        }
        Some(Kind::Open)
    }
}

struct Outcome<W> {
    answer: W,
    /// Live states after the widest single-vertex step.
    peak_states: usize,
}

fn run<W: Weight>(variant: Variant, w: usize, ctx: W::Ctx) -> Outcome<W> {
    assert!(
        (1..=MAX_W).contains(&w),
        "w must be in 1..={MAX_W}: w = {w} needs more key bits than a u128 has"
    );
    let slots = w + 1;
    let mut cur: Map<W> = Map::default();
    cur.insert(Key::ZERO, W::one(ctx));
    let mut answer = W::default();
    let mut peak_states = 0usize;
    let mut p = [EMPTY; MAX_SLOTS];
    let mut q = [EMPTY; MAX_SLOTS];

    for r in 0..w {
        for c in 0..w {
            let last_row = r + 1 == w;
            let last_column = c + 1 == w;
            let last_vertex = last_row && last_column;
            // The next map is usually within a factor of two of this one, so
            // one reservation saves most of the rehashing without slack.
            let mut nxt: Map<W> = Map::with_capacity_and_hasher(cur.len(), FxBuildHasher);
            for (key, count) in &cur {
                key.decode(&mut p[..slots]);
                let nin = usize::from(p[c] != EMPTY) + usize::from(p[c + 1] != EMPTY);
                for &degree in variant.degrees(r, c, w) {
                    let Some(nout) = degree.checked_sub(nin) else {
                        continue;
                    };
                    if nout > 2 {
                        continue;
                    }
                    for out_down in [false, true] {
                        let Some(out_right) = nout.checked_sub(usize::from(out_down)) else {
                            continue;
                        };
                        if out_right > 1 {
                            continue;
                        }
                        let out_right = out_right == 1;
                        if (out_down && last_row) || (out_right && last_column) {
                            continue;
                        }
                        let Some(kind) =
                            apply_vertex(&p[..slots], c, out_down, out_right, &mut q[..slots])
                        else {
                            continue;
                        };
                        let state = &q[..slots];
                        if kind == Kind::CycleClosed && variant != Variant::Cycle {
                            // A closed cycle can never be part of a path.
                            continue;
                        }
                        if kind == Kind::PathClosed && variant == Variant::Cycle {
                            continue;
                        }
                        if variant != Variant::Cycle
                            && state.iter().filter(|&&x| x == TERM).count() > 2
                        {
                            // More than two degree-1 endpoints in total.
                            continue;
                        }
                        if kind != Kind::Open {
                            // Closing early is fatal unless it closes the last
                            // vertex with nothing else left dangling.
                            if last_vertex && state.iter().all(|&x| x == EMPTY) {
                                answer.add_assign(count, ctx);
                            }
                            continue;
                        }
                        let next_key = if last_column && !last_row {
                            Key::encode_shifted(state)
                        } else {
                            Key::encode(state)
                        };
                        nxt.entry(next_key).or_default().add_assign(count, ctx);
                    }
                }
            }
            peak_states = peak_states.max(nxt.len());
            cur = nxt;
        }
    }

    Outcome {
        answer,
        peak_states,
    }
}

fn report<W: Weight>(variant: Variant, w: usize, prime: &str, ctx: W::Ctx) {
    let start = Instant::now();
    let outcome = run::<W>(variant, w, ctx);
    let seconds = start.elapsed().as_secs_f64();
    println!("variant {}", variant.name());
    println!("w {w}");
    println!("prime {prime}");
    println!("answer {}", outcome.answer);
    println!("peak_states {}", outcome.peak_states);
    // The control byte hashbrown keeps per bucket; the map itself holds one
    // bucket per entry at its 7/8 load factor plus the power-of-two rounding.
    println!("bytes_per_entry {}", size_of::<(Key, W)>() + 1);
    println!("seconds {seconds:.3}");
}

const USAGE: &str = "usage: hamref <cycle|corner|free> <w> [--mod P] [--mod-schedule I]";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut modulus: Option<Prime32> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            flag @ ("--mod" | "--mod-schedule") => {
                let is_schedule = flag == "--mod-schedule";
                i += 1;
                let value: u32 = args
                    .get(i)
                    .unwrap_or_else(|| fail(&format!("{flag} needs a value")))
                    .parse()
                    .unwrap_or_else(|_| fail(&format!("{flag} needs a non-negative integer")));
                modulus = Some(if is_schedule {
                    Prime32::from_schedule(value as usize)
                } else {
                    Prime32::new(value)
                });
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            other if other.starts_with('-') => fail(&format!("unknown flag {other}")),
            other => positional.push(other.to_string()),
        }
        i += 1;
    }

    let [name, width] = positional.as_slice() else {
        fail("expected a variant and a width")
    };
    let variant = Variant::parse(name).unwrap_or_else(|| fail(&format!("unknown variant {name}")));
    let w = width
        .parse()
        .unwrap_or_else(|_| fail("w must be an integer"));

    match modulus {
        Some(p) => report::<Mp32>(variant, w, &p.value().to_string(), p),
        None => report::<U256>(variant, w, "none", ()),
    }
}

fn fail(message: &str) -> ! {
    eprintln!("hamref: {message}\n{USAGE}");
    std::process::exit(2)
}

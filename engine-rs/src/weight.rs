//! Weight types carried by the frontier DP.
//!
//! The DP only ever adds weights together (every transition has weight 1), so a
//! weight needs nothing beyond `zero`, `one` and `+=`.
//!
//! # Why weights carry a context
//!
//! The residue modes below are parametrised by a modulus. `Mp61` bakes its
//! Mersenne prime into the type, but the CRT driver of milestone M4 needs
//! *many* different small primes over the project's life (19 + 2 of them for a
//! single `a(28)`, and different subsets on different machines for the
//! cross-checks), so a compile-time-fixed prime is not an option there.
//!
//! [`Weight`] therefore carries an associated [`Weight::Ctx`]: the arithmetic
//! parameters, passed by value into every operation that needs them. It is `()`
//! — and free — for the moduli that are fixed by their type. The engine entry
//! points come in two flavours: the plain ones use `Ctx::default()`, and the
//! `*_ctx` ones take the context explicitly.

use std::fmt;

/// A commutative-monoid weight: the DP starts at [`Weight::one`] and only adds.
pub trait Weight: Clone + Default + PartialEq + Eq + fmt::Display {
    /// Runtime arithmetic parameters, e.g. the prime pair of [`Packed2`].
    ///
    /// `Default` must name a specific, documented choice: it is what every
    /// non-`_ctx` entry point uses.
    type Ctx: Copy + Default + Send + Sync + fmt::Debug;

    fn one(ctx: Self::Ctx) -> Self;
    fn add_assign(&mut self, other: &Self, ctx: Self::Ctx);
}

/// Default Mersenne prime modulus, 2^61 - 1.
pub const P61: u64 = (1 << 61) - 1;

/// Residue mod [`P61`], kept fully reduced in `[0, P61)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mp61(u64);

impl Mp61 {
    pub fn new(v: u64) -> Self {
        Mp61(v % P61)
    }

    /// Wraps a residue that is already in `[0, P61)`.
    ///
    /// For the out-of-core engine, whose file slots hold reduced residues and
    /// which cannot afford a division per slot on the way back in. The caller
    /// owes the invariant; [`crate::m2disk`] checks it with a release
    /// `assert!` on every read.
    #[inline]
    pub fn from_reduced(v: u64) -> Self {
        Mp61(v)
    }

    pub fn value(self) -> u64 {
        self.0
    }
}

impl Weight for Mp61 {
    type Ctx = ();

    fn one((): ()) -> Self {
        Mp61(1)
    }

    fn add_assign(&mut self, other: &Self, (): ()) {
        // Both operands are < 2^61, so the sum cannot overflow u64.
        let s = self.0 + other.0;
        self.0 = if s >= P61 { s - P61 } else { s };
    }
}

impl fmt::Display for Mp61 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Weight for u128 {
    type Ctx = ();

    fn one((): ()) -> Self {
        1
    }

    fn add_assign(&mut self, other: &Self, (): ()) {
        *self = self
            .checked_add(*other)
            .expect("u128 weight overflow; use U256 for N >= 13");
    }
}

// ---------------------------------------------------------------------------
// 31-bit residues: the production CRT lanes
// ---------------------------------------------------------------------------

/// Exclusive upper bound on a lane prime. Two lanes of this width fit one `u64`
/// with a spare bit each, which is what keeps the packed add carry-free.
pub const LANE_LIMIT: u32 = 1 << 31;

/// Deterministic trial division. Only ever called on schedule candidates and on
/// user-supplied primes, i.e. a few hundred times per process.
fn is_prime(n: u32) -> bool {
    if n < 2 {
        return false;
    }
    if n.is_multiple_of(2) {
        return n == 2;
    }
    let mut d = 3u64;
    let n64 = u64::from(n);
    while d * d <= n64 {
        if n64 % d == 0 {
            return false;
        }
        d += 2;
    }
    true
}

/// The `count` largest primes below 2^31, in descending order.
///
/// This is the production prime schedule, and it is deliberately *derivable
/// rather than tabulated*: a reproducer needs only the rule "the k-th largest
/// prime below 2^31", not a list to be trusted. The project's brief sized a
/// full `a(28)` reconstruction at 19 such primes (177 digits ~ 585 bits,
/// 19 x 31 = 589) plus 2 redundant ones for RNS error detection and location,
/// so a run schedule is `prime_schedule(21)` and one machine takes a contiguous
/// slice of it.
///
/// The first entry is 2^31 - 1, the Mersenne prime M31.
pub fn prime_schedule(count: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(count);
    let mut candidate = LANE_LIMIT - 1;
    while out.len() < count {
        if is_prime(candidate) {
            out.push(candidate);
        }
        candidate -= 2;
    }
    out
}

/// One 31-bit lane prime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prime32(u32);

impl Prime32 {
    /// Panics unless `p` is a prime below 2^31.
    pub fn new(p: u32) -> Self {
        assert!(p < LANE_LIMIT, "lane prime {p} is not below 2^31");
        assert!(is_prime(p), "lane modulus {p} is not prime");
        Prime32(p)
    }

    /// The `index`-th entry of [`prime_schedule`], counting from 0.
    pub fn from_schedule(index: usize) -> Self {
        Prime32(prime_schedule(index + 1)[index])
    }

    pub fn value(self) -> u32 {
        self.0
    }
}

impl Default for Prime32 {
    /// Schedule entry 0, i.e. 2^31 - 1.
    fn default() -> Self {
        Prime32::from_schedule(0)
    }
}

/// A residue mod one runtime 31-bit prime, kept fully reduced.
///
/// Half the width of [`Mp61`] per slot, and the lane that [`Packed2`] doubles
/// up. It exists in its own right as the reference the packed lanes are tested
/// against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mp32(u32);

impl Mp32 {
    pub fn new(v: u32, p: Prime32) -> Self {
        Mp32(v % p.0)
    }

    /// Wraps a residue that is already below the lane prime; see
    /// [`Mp61::from_reduced`] for why the unchecked form exists.
    #[inline]
    pub fn from_reduced(v: u32) -> Self {
        Mp32(v)
    }

    pub fn value(self) -> u32 {
        self.0
    }
}

impl Weight for Mp32 {
    type Ctx = Prime32;

    fn one(_p: Prime32) -> Self {
        Mp32(1)
    }

    fn add_assign(&mut self, other: &Self, p: Prime32) {
        // Both operands are < 2^31, so the sum fits u32.
        let s = self.0 + other.0;
        self.0 = if s >= p.0 { s - p.0 } else { s };
    }
}

impl fmt::Display for Mp32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The two lane primes of a [`Packed2`] pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrimePair {
    pub p0: Prime32,
    pub p1: Prime32,
}

impl PrimePair {
    /// Panics unless both are distinct primes below 2^31 — distinct because two
    /// equal lanes would report one residue twice and silently halve a run's
    /// CRT coverage.
    pub fn new(p0: u32, p1: u32) -> Self {
        assert_ne!(p0, p1, "a packed pass needs two distinct lane primes");
        PrimePair {
            p0: Prime32::new(p0),
            p1: Prime32::new(p1),
        }
    }

    /// Pass `index` of the production schedule: entries `2*index` and
    /// `2*index + 1` of [`prime_schedule`]. A 23-prime `a(28)` run is passes
    /// 0..=10 plus one odd lane, so the pass index is all a run script needs to
    /// name its arithmetic.
    pub fn from_schedule(index: usize) -> Self {
        let s = prime_schedule(2 * index + 2);
        PrimePair {
            p0: Prime32(s[2 * index]),
            p1: Prime32(s[2 * index + 1]),
        }
    }
}

impl Default for PrimePair {
    /// Schedule pass 0: the two largest primes below 2^31.
    fn default() -> Self {
        PrimePair::from_schedule(0)
    }
}

/// Two independent 31-bit residues in one `u64`: lane 0 in the low 32 bits,
/// lane 1 in the high 32 bits, each fully reduced modulo its own prime.
///
/// Same 8 bytes per array slot as [`Mp61`], but it retires two CRT primes per
/// pass instead of one. The project's brief budgeted 19 + 2 primes of 31 bits
/// for `a(28)`; at one prime per pass that is 21 sweeps of the whole array, at
/// two it is 11.
///
/// # Why the lanes cannot interfere
///
/// The whole argument is the invariant "every lane is `< 2^31`": a lane sum is
/// then `< 2^32`, so it cannot carry out of its own 32-bit field, and the
/// conditional subtract restores the invariant. The lane below the modulus has
/// a spare bit, which is the point of choosing 31-bit primes rather than
/// 32-bit ones.
///
/// The invariant is what is load-bearing, not the way the add is written: with
/// it, adding the packed words in one instruction would be equally correct
/// (mutation-tested — see `tests::packed_lanes_are_independent_of_each_other`).
/// The lanes are extracted anyway so that the code states the reasoning it
/// depends on, and so that widening a lane later fails loudly rather than
/// silently. Values only enter through [`Packed2::from_lanes`] and
/// [`Packed2::one`], both of which establish the invariant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Packed2(u64);

const LANE_MASK: u64 = 0xffff_ffff;

impl Packed2 {
    pub fn from_lanes(lo: u32, hi: u32, primes: PrimePair) -> Self {
        Packed2(u64::from(lo % primes.p0.0) | (u64::from(hi % primes.p1.0) << 32))
    }

    /// `(lane 0, lane 1)`.
    #[inline]
    pub fn lanes(self) -> (u32, u32) {
        ((self.0 & LANE_MASK) as u32, (self.0 >> 32) as u32)
    }

    /// The packed word, for layer hashing and bit-identity comparisons.
    #[inline]
    pub fn raw(self) -> u64 {
        self.0
    }

    /// Rebuilds a packed word whose two lanes are already reduced; see
    /// [`Mp61::from_reduced`] for why the unchecked form exists.
    #[inline]
    pub fn from_raw(v: u64) -> Self {
        Packed2(v)
    }
}

impl Weight for Packed2 {
    type Ctx = PrimePair;

    fn one(_primes: PrimePair) -> Self {
        Packed2(1 | (1 << 32))
    }

    #[inline]
    fn add_assign(&mut self, other: &Self, primes: PrimePair) {
        let (p0, p1) = (u64::from(primes.p0.0), u64::from(primes.p1.0));
        // Lanes are extracted before adding, so the low lane's carry has
        // nowhere to go but the (discarded) bit 32 of its own sum.
        let lo = (self.0 & LANE_MASK) + (other.0 & LANE_MASK);
        let hi = (self.0 >> 32) + (other.0 >> 32);
        let lo = if lo >= p0 { lo - p0 } else { lo };
        let hi = if hi >= p1 { hi - p1 } else { hi };
        self.0 = lo | (hi << 32);
    }
}

impl fmt::Display for Packed2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (lo, hi) = self.lanes();
        write!(f, "{lo}|{hi}")
    }
}

/// Add-only 256-bit unsigned integer, little-endian limbs.
///
/// Exists because a(13) = 6.9e40 already exceeds `u128::MAX` = 3.4e38, so the
/// exact mode needs more than 128 bits. 256 bits covers a(N) well past any N
/// this stage can reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct U256([u64; 4]);

impl U256 {
    pub fn from_u128(v: u128) -> Self {
        U256([v as u64, (v >> 64) as u64, 0, 0])
    }

    /// Parses a non-empty decimal string. Returns `None` on a bad digit.
    pub fn from_dec_str(s: &str) -> Option<Self> {
        if s.is_empty() {
            return None;
        }
        let mut acc = U256::default();
        for ch in s.chars() {
            let d = ch.to_digit(10)?;
            acc.mul_add_small(10, d as u64);
        }
        Some(acc)
    }

    fn mul_add_small(&mut self, mul: u64, add: u64) {
        let mut carry = add as u128;
        for limb in &mut self.0 {
            let prod = *limb as u128 * mul as u128 + carry;
            *limb = prod as u64;
            carry = prod >> 64;
        }
        assert_eq!(carry, 0, "U256 overflow");
    }

    /// Divides in place by `d`, returning the remainder.
    fn div_rem_small(&mut self, d: u64) -> u64 {
        let mut rem = 0u128;
        for limb in self.0.iter_mut().rev() {
            let cur = (rem << 64) | *limb as u128;
            *limb = (cur / d as u128) as u64;
            rem = cur % d as u128;
        }
        rem as u64
    }

    /// `self mod m`, for checking a residue lane against an exact value.
    pub fn rem_small(mut self, m: u64) -> u64 {
        let mut rem = 0u128;
        for limb in self.0.iter_mut().rev() {
            let cur = (rem << 64) | *limb as u128;
            rem = cur % m as u128;
        }
        rem as u64
    }
}

impl Weight for U256 {
    type Ctx = ();

    fn one((): ()) -> Self {
        U256([1, 0, 0, 0])
    }

    fn add_assign(&mut self, other: &Self, (): ()) {
        let mut carry = 0u64;
        for i in 0..4 {
            let (s, c1) = self.0[i].overflowing_add(other.0[i]);
            let (s, c2) = s.overflowing_add(carry);
            self.0[i] = s;
            carry = u64::from(c1) + u64::from(c2);
        }
        assert_eq!(carry, 0, "U256 overflow");
    }
}

impl fmt::Display for U256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == [0; 4] {
            return write!(f, "0");
        }
        // Peel off 19 decimal digits at a time (10^19 < 2^64).
        let mut n = *self;
        let mut chunks = Vec::new();
        while n.0 != [0; 4] {
            chunks.push(n.div_rem_small(10_000_000_000_000_000_000));
        }
        write!(f, "{}", chunks.pop().expect("nonzero"))?;
        for c in chunks.iter().rev() {
            write!(f, "{c:019}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn u256_decimal_roundtrip() {
        for s in [
            "0",
            "1",
            "9999999999999999999",
            "10000000000000000000",
            "64528039343270018963357185158482118",
            "69450664761521361664274701548907358996488",
        ] {
            let v = U256::from_dec_str(s).expect("parses");
            assert_eq!(v.to_string(), s);
        }
    }

    #[test]
    fn u256_add_matches_u128() {
        let a: u128 = 0xdead_beef_1234_5678_9abc_def0_1122_3344;
        let b: u128 = 0x0fed_cba9_8765_4321_1111_2222_3333_4444;
        let mut x = U256::from_u128(a);
        x.add_assign(&U256::from_u128(b), ());
        assert_eq!(x.to_string(), (a + b).to_string());
    }

    #[test]
    fn u256_rem_small_matches_u128() {
        let a: u128 = 41_044_208_702_632_496_804;
        for m in [P61, 2_147_483_647, 2_147_483_629] {
            assert_eq!(U256::from_u128(a).rem_small(m), (a % u128::from(m)) as u64);
        }
    }

    #[test]
    fn mp61_wraps() {
        let mut x = Mp61::new(P61 - 1);
        x.add_assign(&Mp61::one(()), ());
        assert_eq!(x.value(), 0);
        x.add_assign(&Mp61::new(5), ());
        assert_eq!(x.value(), 5);
    }

    /// The schedule must be derivable, descending, prime, and start at M31.
    #[test]
    fn prime_schedule_is_the_largest_primes_below_2_31() {
        let s = prime_schedule(21);
        assert_eq!(s.len(), 21);
        assert_eq!(s[0], LANE_LIMIT - 1, "2^31 - 1 is the Mersenne prime M31");
        for w in s.windows(2) {
            assert!(w[0] > w[1], "schedule must be descending");
        }
        for &p in &s {
            assert!(p < LANE_LIMIT && is_prime(p), "{p} is not a 31-bit prime");
        }
        // Nothing prime is skipped between consecutive entries.
        for w in s.windows(2) {
            for c in (w[1] + 1)..w[0] {
                assert!(!is_prime(c), "{c} was skipped");
            }
        }
        // The brief's run schedule is 19 primes to cover ~585 bits plus 2
        // redundant ones, and asking for fewer must return a prefix of it.
        assert_eq!(prime_schedule(2), vec![s[0], s[1]]);
        assert_eq!(prime_schedule(21).len(), 21);
    }

    #[test]
    fn prime_pair_indexes_the_schedule() {
        let s = prime_schedule(8);
        for i in 0..4 {
            let pair = PrimePair::from_schedule(i);
            assert_eq!(pair.p0.value(), s[2 * i]);
            assert_eq!(pair.p1.value(), s[2 * i + 1]);
        }
        assert_eq!(PrimePair::default(), PrimePair::from_schedule(0));
        assert_eq!(Prime32::default().value(), s[0]);
    }

    #[test]
    #[should_panic(expected = "is not prime")]
    fn composite_modulus_is_rejected() {
        Prime32::new(2_147_483_645);
    }

    #[test]
    #[should_panic(expected = "distinct lane primes")]
    fn repeated_lane_prime_is_rejected() {
        PrimePair::new(2_147_483_647, 2_147_483_647);
    }

    #[test]
    fn mp32_wraps() {
        let p = Prime32::from_schedule(1);
        let mut x = Mp32::new(p.value() - 1, p);
        x.add_assign(&Mp32::one(p), p);
        assert_eq!(x.value(), 0);
        x.add_assign(&Mp32::new(5, p), p);
        assert_eq!(x.value(), 5);
    }

    /// The property the whole packed mode rests on: each lane of a `Packed2`
    /// add equals the `Mp32` add with that lane's prime, and neither lane's
    /// inputs can move the other lane's output.
    ///
    /// Mutations that fail here (verified): reducing the low lane by `p1`, and
    /// dropping either lane's conditional subtract — which lets that lane grow
    /// past `2^31` and carry into its neighbour.
    ///
    /// Two mutations do **not** fail, and that is correct rather than a hole:
    /// adding the packed words directly, and masking with `2^31 - 1` instead of
    /// `2^32 - 1`. Under the `< 2^31` lane invariant both are the same program
    /// — a lane sum never reaches `2^32`, and a lane value never sets bit 31.
    #[test]
    fn packed_lanes_are_independent_of_each_other() {
        let primes = PrimePair::default();
        let (p0, p1) = (primes.p0, primes.p1);
        // Values chosen to straddle every boundary that could leak a carry:
        // just under each prime, just under 2^31, and the wrap points.
        let probes: [u32; 8] = [
            0,
            1,
            2,
            p0.value() - 1,
            p1.value() - 1,
            p0.value() / 2,
            p1.value() / 2 + 1,
            LANE_LIMIT - 1 - 17,
        ];
        for &a0 in &probes {
            for &a1 in &probes {
                for &b0 in &probes {
                    for &b1 in &probes {
                        let mut x = Packed2::from_lanes(a0, a1, primes);
                        x.add_assign(&Packed2::from_lanes(b0, b1, primes), primes);
                        let (got0, got1) = x.lanes();

                        let mut want0 = Mp32::new(a0, p0);
                        want0.add_assign(&Mp32::new(b0, p0), p0);
                        let mut want1 = Mp32::new(a1, p1);
                        want1.add_assign(&Mp32::new(b1, p1), p1);

                        assert_eq!(got0, want0.value(), "lane 0: {a0}+{b0} (other {a1}+{b1})");
                        assert_eq!(got1, want1.value(), "lane 1: {a1}+{b1} (other {a0}+{b0})");
                        assert!(got0 < p0.value() && got1 < p1.value(), "lane not reduced");
                    }
                }
            }
        }
    }

    /// Lane 1 must be untouched by *any* sequence of lane-0 traffic, including
    /// one that crosses the modulus many times.
    #[test]
    fn packed_lane_one_survives_lane_zero_wrapping() {
        let primes = PrimePair::default();
        let sentinel = primes.p1.value() - 3;
        let mut x = Packed2::from_lanes(0, sentinel, primes);
        let step = Packed2::from_lanes(primes.p0.value() - 1, 0, primes);
        for _ in 0..1000 {
            x.add_assign(&step, primes);
            assert_eq!(x.lanes().1, sentinel, "lane 1 moved");
        }
        // 1000 * (p0 - 1) mod p0 = -1000 mod p0.
        assert_eq!(x.lanes().0, primes.p0.value() - 1000);
    }

    #[test]
    fn packed_one_is_one_in_both_lanes() {
        for i in 0..3 {
            let primes = PrimePair::from_schedule(i);
            assert_eq!(Packed2::one(primes).lanes(), (1, 1));
            assert_eq!(Packed2::default().lanes(), (0, 0));
            assert_eq!(Packed2::one(primes).raw(), 1 | (1 << 32));
        }
    }
}

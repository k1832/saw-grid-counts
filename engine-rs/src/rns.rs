//! Milestone M3, component 3: redundant residue checking.
//!
//! A production run produces one residue of `a(N)` per prime. `CLAUDE.md` §5
//! requires **at least two redundant primes** beyond the number needed to pin
//! the value down, so a set of `k` residues is over-provisioned: any `k - 2` of
//! them already determine `a(N)`. That slack is what lets this module do more
//! than detect a disagreement — it can say *which* residue is wrong and what the
//! value would have been without it.
//!
//! The threat model is `CLAUDE.md` §6c's DEFAULT one: **random hardware
//! faults**, not an adversary. A machine that returns a wrong residue for one
//! prime — a bad DIMM, a mercurial core, a bit rotting on an SSD — is what this
//! catches. Nothing here is sound against someone who chooses the residues.
//!
//! # The test
//!
//! Let `R` be the product of the `k - 2` *smallest* primes, so every `(k-2)`
//! subset has a dynamic range of at least `R`.
//!
//! - CRT all `k` residues into `X`. If `X < R` the set is **consistent**: one
//!   in-range integer explains every residue.
//! - Otherwise, for each `i`, CRT the `k - 1` residues excluding `i`. Exactly
//!   one index whose reconstruction lands below `R` **locates** a fault, and
//!   that reconstruction is the value.
//! - Zero or several such indices: **not attributable** to one residue, and the
//!   caller is told that rather than handed a number.
//!
//! # The theorem, with its hypothesis
//!
//! > **If** the true value `V` satisfies `V < R`, **and** at most one of the
//! > `k` residues is wrong, **then**: the set is consistent exactly when no
//! > residue is wrong; and when one is, exactly one index's exclusion lands
//! > below `R`, that index is the faulty one, and its reconstruction is `V`.
//!
//! Under those two hypotheses location is **deterministic**, not probabilistic.
//! For any `i != c` (the fault at `c`), the excluded-`i` subset still contains
//! the bad residue, so its reconstruction `X_i` agrees with `V` on the `k - 2`
//! primes other than `i` and `c`. Write `M` for the product of those:
//! `X_i = V + t*M` for some integer `t`. `M >= R` because `R` is the product of
//! the `k - 2` *smallest* primes, so `t >= 1` forces `X_i >= R`, and `t <= -1`
//! forces `X_i < R - M <= 0`, which a CRT representative cannot be. So `t = 0`
//! is impossible (it would mean `X_i = V`, contradicting the bad residue) and
//! every `X_i` with `i != c` is at or above `R`. The same argument on `k - 1`
//! shared primes shows a set with one fault is never reported consistent.
//!
//! Two or more faults are likewise never *mis*-attributed to one of the faulty
//! residues, by the same counting. The only false-attribution route left
//! *inside* the hypotheses is excluding a *clean* index while two faults
//! remain: that reconstruction shares only `k - 3` primes with `V` and can in
//! principle land below `R`, with probability about `R / prod(k-1 primes)` —
//! one prime's worth, roughly `2^-31` per index for 31-bit lanes. That residual
//! is a probability over the *fault*, not over any randomness of ours, and it
//! is one reason this is a hardware-fault check and not a proof.
//!
//! # `V < R` is a hypothesis, not something the residues can establish
//!
//! This is the part it is easy to state too strongly, so it is stated here in
//! full. A residue vector is all this module sees, and two explanations of the
//! same vector are **information-theoretically indistinguishable**:
//!
//! 1. the true value is `V < R` and residue `c` is wrong;
//! 2. no residue is wrong at all, and the true value is `X = CRT(all k)`, which
//!    is `>= R` — i.e. the set was **under-provisioned** for it.
//!
//! Both reproduce the vector exactly, so no amount of arithmetic on the
//! residues can choose between them. A `Located` verdict is therefore only as
//! trustworthy as the provisioning: read literally it says "*if* the value is
//! below `R`, the fault is at `c`", and an under-provisioned clean run is
//! reported as a located fault rather than as the under-provisioning it is.
//! The same cuts the other way — an under-provisioned run whose exclusions all
//! land at or above `R` comes back `Unattributable`, which is likewise not
//! distinguishable from a genuine double fault.
//!
//! **So provisioning is part of the protocol, not an afterthought.** `k` must
//! be chosen *before* the run from a trusted a-priori bound on the size of the
//! answer — the OEIS b-file for a term being reproduced, or the growth-constant
//! estimate `a(N) ~ a(N-1) * lambda^(2N-1)` for a new one (`CLAUDE.md` §1) —
//! as
//!
//! ```text
//! k >= ceil(bits(V) / 31) + 2        for 31-bit lanes
//! ```
//!
//! which is exactly `CLAUDE.md` §5's "enough primes for the value plus two
//! redundant", and why §5 records 21 + 2 for `a(28)` rather than 21. Choosing
//! `k` from the *reconstructed* value instead would be circular. [`RnsSet::range`]
//! reports `R` so the margin `bits(R) - bits(V)` can be quoted with any verdict;
//! a margin under one lane means the next term, or a value one prime larger
//! than expected, would fall outside the hypothesis.

use std::fmt;

// ---------------------------------------------------------------------------
// A minimal add-and-multiply big unsigned integer
// ---------------------------------------------------------------------------

/// Little-endian `u64` limbs, normalised so the top limb is non-zero.
///
/// `a(28)` needs ~585 bits, past [`crate::U256`], and the operations a Garner
/// reconstruction and a decimal print need are only "multiply by a small,
/// add a small, divide by a small". That is small enough to keep in the crate
/// rather than take a dependency for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Big {
    limbs: Vec<u64>,
}

impl Big {
    pub fn zero() -> Self {
        Big { limbs: Vec::new() }
    }

    pub fn from_u64(v: u64) -> Self {
        let mut b = Big { limbs: vec![v] };
        b.norm();
        b
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn norm(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    /// `self = self * mul + add`.
    pub fn mul_add_small(&mut self, mul: u64, add: u64) {
        let mut carry = u128::from(add);
        for limb in &mut self.limbs {
            let prod = u128::from(*limb) * u128::from(mul) + carry;
            *limb = prod as u64;
            carry = prod >> 64;
        }
        while carry > 0 {
            self.limbs.push(carry as u64);
            carry >>= 64;
        }
        self.norm();
    }

    /// Divides in place by `d`, returning the remainder.
    fn div_rem_small(&mut self, d: u64) -> u64 {
        let mut rem = 0u128;
        for limb in self.limbs.iter_mut().rev() {
            let cur = (rem << 64) | u128::from(*limb);
            *limb = (cur / u128::from(d)) as u64;
            rem = cur % u128::from(d);
        }
        self.norm();
        rem as u64
    }

    /// `self = self - v`. Panics if `v > self`.
    pub fn sub_small(&mut self, v: u64) {
        let mut borrow = u128::from(v);
        for limb in &mut self.limbs {
            if borrow == 0 {
                break;
            }
            let cur = u128::from(*limb);
            if cur >= borrow {
                *limb = (cur - borrow) as u64;
                borrow = 0;
            } else {
                *limb = (cur + (1u128 << 64) - borrow) as u64;
                borrow = 1;
            }
        }
        assert_eq!(borrow, 0, "Big::sub_small underflow");
        self.norm();
    }

    /// `self mod m`.
    pub fn rem_small(&self, m: u64) -> u64 {
        let mut rem = 0u128;
        for limb in self.limbs.iter().rev() {
            rem = ((rem << 64) | u128::from(*limb)) % u128::from(m);
        }
        rem as u64
    }

    /// Parses a non-empty decimal string; `None` on any non-digit.
    pub fn from_dec_str(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let mut acc = Big::zero();
        for ch in s.chars() {
            acc.mul_add_small(10, u64::from(ch.to_digit(10)?));
        }
        Some(acc)
    }

    /// Number of significant bits; `0` for zero.
    pub fn bits(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(top) => 64 * self.limbs.len() - top.leading_zeros() as usize,
        }
    }

    pub fn digits(&self) -> usize {
        self.to_string().len()
    }
}

impl Ord for Big {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.limbs
            .len()
            .cmp(&other.limbs.len())
            .then_with(|| self.limbs.iter().rev().cmp(other.limbs.iter().rev()))
    }
}

impl PartialOrd for Big {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Big {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return write!(f, "0");
        }
        // 10^19 < 2^64, so each division peels off 19 decimal digits.
        let mut n = self.clone();
        let mut chunks = Vec::new();
        while !n.is_zero() {
            chunks.push(n.div_rem_small(10_000_000_000_000_000_000));
        }
        write!(f, "{}", chunks.pop().expect("non-zero"))?;
        for c in chunks.iter().rev() {
            write!(f, "{c:019}")?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// CRT
// ---------------------------------------------------------------------------

/// `a^-1 mod m` by the extended Euclidean algorithm. `a` and `m` must be
/// coprime and `m > 1`.
fn inv_mod(a: u64, m: u64) -> u64 {
    let (mut old_r, mut r) = (a as i128, m as i128);
    let (mut old_s, mut s) = (1i128, 0i128);
    while r != 0 {
        let q = old_r / r;
        (old_r, r) = (r, old_r - q * r);
        (old_s, s) = (s, old_s - q * s);
    }
    assert_eq!(old_r, 1, "{a} and {m} are not coprime");
    old_s.rem_euclid(m as i128) as u64
}

/// Garner's mixed-radix reconstruction: the unique `X` in `[0, prod p_i)` with
/// `X = v_i (mod p_i)`.
///
/// The moduli must be pairwise coprime and below `2^32`, so every intermediate
/// product fits a `u64`.
pub fn crt(residues: &[(u64, u64)]) -> Big {
    let m = residues.len();
    let mut coeff = vec![0u64; m];
    for i in 0..m {
        let (p, v) = residues[i];
        assert!(p > 1 && p < 1 << 32, "modulus {p} outside 2 ..= 2^32");
        assert!(v < p, "residue {v} is not reduced mod {p}");
        let mut t = v;
        for k in 0..i {
            let pk = residues[k].0 % p;
            // t <- (t - coeff[k]) * pk^-1, all mod p.
            t = (t + p - coeff[k] % p) % p;
            t = (u128::from(t) * u128::from(inv_mod(pk, p)) % u128::from(p)) as u64;
        }
        coeff[i] = t;
    }
    // Horner from the top: X = c0 + p0*(c1 + p1*(c2 + ...)).
    let mut x = Big::zero();
    for i in (0..m).rev() {
        if i + 1 < m {
            x.mul_add_small(residues[i].0, coeff[i]);
        } else {
            x = Big::from_u64(coeff[i]);
        }
    }
    x
}

// ---------------------------------------------------------------------------
// The redundant set
// ---------------------------------------------------------------------------

/// One `(prime, residue)` pair, with the label it came in under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Residue {
    pub prime: u64,
    pub value: u64,
    /// Free-form provenance from the input file, e.g. the run directory.
    pub label: String,
}

/// A set of residues with at least two redundant primes.
#[derive(Clone, Debug, Default)]
pub struct RnsSet {
    pub residues: Vec<Residue>,
}

/// What [`RnsSet::check`] concluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every residue agrees on one in-range value.
    Consistent { value: Big },
    /// Exactly one residue is inconsistent with the rest, and excluding it
    /// leaves an in-range value.
    ///
    /// Conditional on `V < R`, as the module doc spells out: a clean set whose
    /// value is past the range of the `k - 2` smallest primes can produce this
    /// verdict too, and the residues cannot tell the two apart. Trust it only
    /// against a provisioning chosen from a trusted bound on the value's size.
    Located {
        index: usize,
        prime: u64,
        found: u64,
        expected: u64,
        value: Big,
    },
    /// Not attributable to a single residue.
    Unattributable {
        /// Indices whose exclusion left an in-range value; `0` or `>= 2` of them.
        candidates: Vec<usize>,
        reason: String,
    },
}

impl RnsSet {
    pub fn new(residues: Vec<Residue>) -> Self {
        RnsSet { residues }
    }

    /// Rejects a set this module cannot reason about, rather than reasoning
    /// about it wrongly.
    pub fn validate(&self) -> Result<(), String> {
        if self.residues.len() < 3 {
            return Err(format!(
                "a redundant set needs at least 3 residues (2 redundant primes \
                 plus one carrying the value); got {}",
                self.residues.len()
            ));
        }
        for (i, r) in self.residues.iter().enumerate() {
            if r.prime < 2 || r.prime >= 1 << 32 {
                return Err(format!(
                    "residue {i}: modulus {} outside 2 ..= 2^32",
                    r.prime
                ));
            }
            if r.value >= r.prime {
                return Err(format!(
                    "residue {i}: {} is not reduced mod {}",
                    r.value, r.prime
                ));
            }
            for (k, other) in self.residues.iter().enumerate().take(i) {
                if other.prime == r.prime {
                    return Err(format!(
                        "residues {k} and {i} share the modulus {} — a repeated \
                         prime is not redundancy",
                        r.prime
                    ));
                }
                if gcd(other.prime, r.prime) != 1 {
                    return Err(format!(
                        "moduli {} and {} are not coprime",
                        other.prime, r.prime
                    ));
                }
            }
        }
        Ok(())
    }

    /// The guaranteed dynamic range: the product of the `k - 2` smallest
    /// primes, i.e. the largest value every `(k-2)`-subset still pins down.
    ///
    /// `1` for a set too small to have two spare primes — [`RnsSet::validate`]
    /// rejects those, and this must not underflow on the way there.
    pub fn range(&self) -> Big {
        let mut primes: Vec<u64> = self.residues.iter().map(|r| r.prime).collect();
        primes.sort_unstable();
        let mut acc = Big::from_u64(1);
        for p in primes.iter().take(self.residues.len().saturating_sub(2)) {
            acc.mul_add_small(*p, 0);
        }
        acc
    }

    fn pairs(&self, skip: Option<usize>) -> Vec<(u64, u64)> {
        self.residues
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != skip)
            .map(|(_, r)| (r.prime, r.value))
            .collect()
    }

    /// Verifies the set, and locates a single faulty residue if there is one.
    pub fn check(&self) -> Result<Verdict, String> {
        self.validate()?;
        let range = self.range();

        let whole = crt(&self.pairs(None));
        if whole < range {
            return Ok(Verdict::Consistent { value: whole });
        }

        let mut candidates = Vec::new();
        let mut value = Big::zero();
        for i in 0..self.residues.len() {
            let x = crt(&self.pairs(Some(i)));
            if x < range {
                candidates.push(i);
                value = x;
            }
        }
        match candidates.len() {
            1 => {
                let i = candidates[0];
                let r = &self.residues[i];
                Ok(Verdict::Located {
                    index: i,
                    prime: r.prime,
                    found: r.value,
                    expected: value.rem_small(r.prime),
                    value,
                })
            }
            0 => Ok(Verdict::Unattributable {
                candidates,
                reason: format!(
                    "no single residue explains the disagreement. Two possibilities, \
                     which the residues alone cannot separate: two or more residues \
                     are corrupt, or the set is under-provisioned and the true value \
                     is at or beyond the {}-digit ({}-bit) range of the {} smallest \
                     primes. Deciding between them needs a trusted bound on the \
                     value's size, not more arithmetic on these residues",
                    range.digits(),
                    range.bits(),
                    self.residues.len() - 2
                ),
            }),
            _ => Ok(Verdict::Unattributable {
                candidates: candidates.clone(),
                reason: format!(
                    "{} residues each explain the disagreement on their own \
                     ({candidates:?}); the set cannot attribute it",
                    candidates.len()
                ),
            }),
        }
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Parses the residue-file format: `#` comments, blank lines ignored, and
/// otherwise `<prime> <residue> [label...]` per line.
pub fn parse_residue_file(text: &str) -> Result<RnsSet, String> {
    let mut out = Vec::new();
    for (ln, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.split_whitespace();
        let prime = it
            .next()
            .and_then(|t| t.parse::<u64>().ok())
            .ok_or_else(|| format!("line {}: expected a prime", ln + 1))?;
        let value = it
            .next()
            .and_then(|t| t.parse::<u64>().ok())
            .ok_or_else(|| format!("line {}: expected a residue", ln + 1))?;
        let label = it.collect::<Vec<_>>().join(" ");
        out.push(Residue {
            prime,
            value,
            label,
        });
    }
    Ok(RnsSet::new(out))
}

/// The residue set of a known value under the first `count` schedule primes —
/// how a b-file entry is turned into something [`RnsSet::check`] can chew on.
pub fn residues_of(value: &Big, count: usize) -> RnsSet {
    RnsSet::new(
        crate::weight::prime_schedule(count)
            .into_iter()
            .map(|p| Residue {
                prime: u64::from(p),
                value: value.rem_small(u64::from(p)),
                label: String::new(),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_for(value: &Big, count: usize) -> RnsSet {
        residues_of(value, count)
    }

    /// `a(25)` from `lit/b007764.txt`: 140 digits, well past `u128`.
    fn a25() -> Big {
        Big::from_dec_str(
            "12371712231207064758338744862673570832373041989012943539678727080\
             4849516955159304856413945507921530371918580282125122809266003045\
             81386791094",
        )
        .expect("decimal")
    }

    #[test]
    fn big_decimal_round_trips() {
        for s in [
            "0",
            "1",
            "9999999999999999999",
            "10000000000000000000",
            "64528039343270018963357185158482118",
        ] {
            assert_eq!(Big::from_dec_str(s).expect("parses").to_string(), s);
        }
        assert_eq!(a25().digits(), 140);
    }

    #[test]
    fn big_orders_by_magnitude() {
        let a = Big::from_dec_str("340282366920938463463374607431768211456").unwrap();
        let b = Big::from_dec_str("340282366920938463463374607431768211455").unwrap();
        assert!(b < a);
        assert!(Big::zero() < b);
        assert_eq!(a.cmp(&a.clone()), std::cmp::Ordering::Equal);
    }

    #[test]
    fn crt_reconstructs_a_known_value() {
        let v = a25();
        let set = set_for(&v, 21);
        let got = crt(&set.pairs(None));
        assert_eq!(got, v);
        // And every residue is what reducing the value gives.
        for r in &set.residues {
            assert_eq!(v.rem_small(r.prime), r.value);
        }
    }

    /// A clean set is consistent at every size that covers the value: `a(7)`
    /// fits in one 31-bit prime, so three primes suffice; `a(9)` needs two, so
    /// four; `a(25)` is 140 digits and needs 15 plus the two spares.
    #[test]
    fn a_clean_set_is_consistent() {
        let a7 = Big::from_dec_str("575780564").expect("a(7)");
        let a9 = Big::from_dec_str("3266598486981642").expect("a(9)");
        for (v, count) in [
            (a7, 3usize),
            (a9.clone(), 4),
            (a9, 21),
            (a25(), 17),
            (a25(), 21),
        ] {
            let set = set_for(&v, count);
            match set.check().expect("valid set") {
                Verdict::Consistent { value } => assert_eq!(value, v, "count {count}"),
                other => panic!("clean set at count {count} reported {other:?}"),
            }
        }
    }

    /// The M3 gate for component 3: one corrupted residue is *located*, not
    /// merely detected, and the corrected value comes back.
    #[test]
    fn a_single_corrupt_residue_is_located_and_corrected() {
        let v = a25();
        // Several corruption patterns, at several positions in the set.
        let deltas: [i64; 5] = [1, -1, 1 << 20, -(1 << 30), 123_456_789];
        for count in [17usize, 21] {
            for idx in [0usize, 1, 3, count - 1] {
                for d in deltas {
                    let mut set = set_for(&v, count);
                    let p = set.residues[idx].prime as i64;
                    let good = set.residues[idx].value as i64;
                    let bad = (good + d).rem_euclid(p) as u64;
                    if bad == set.residues[idx].value {
                        continue;
                    }
                    set.residues[idx].value = bad;
                    match set.check().expect("valid set") {
                        Verdict::Located {
                            index,
                            prime,
                            found,
                            expected,
                            value,
                        } => {
                            assert_eq!(index, idx, "count {count}, delta {d}");
                            assert_eq!(prime, p as u64);
                            assert_eq!(found, bad);
                            assert_eq!(expected, v.rem_small(p as u64));
                            assert_eq!(value, v, "corrected value");
                        }
                        other => panic!("count {count} idx {idx} delta {d}: {other:?}"),
                    }
                }
            }
        }
    }

    /// A residue set whose value fills the whole range still locates a fault:
    /// the guarantee is about the `k - 2` bound, not about the value being
    /// small.
    #[test]
    fn location_works_at_the_edge_of_the_range() {
        // The largest value the guarantee covers: one below the product of the
        // k - 2 smallest primes.
        let range = residues_of(&Big::from_u64(0), 5).range();
        let mut v = range.clone();
        v.sub_small(1);
        assert!(v < range);

        let mut set = residues_of(&v, 5);
        set.residues[2].value = (set.residues[2].value + 7) % set.residues[2].prime;
        match set.check().expect("valid") {
            Verdict::Located { index, value, .. } => {
                assert_eq!(index, 2);
                assert_eq!(value, v);
            }
            other => panic!("{other:?}"),
        }
    }

    /// Two faults must not be dressed up as one.
    #[test]
    fn double_corruption_is_not_attributable() {
        let v = a25();
        for (i, k) in [(0usize, 1usize), (2, 9), (5, 20), (19, 20)] {
            let mut set = set_for(&v, 21);
            set.residues[i].value = (set.residues[i].value + 1) % set.residues[i].prime;
            set.residues[k].value = (set.residues[k].value + 12345) % set.residues[k].prime;
            match set.check().expect("valid set") {
                Verdict::Unattributable { candidates, .. } => {
                    assert!(
                        candidates.len() != 1,
                        "a double fault produced a single candidate"
                    );
                }
                other => panic!("double fault at ({i}, {k}) reported {other:?}"),
            }
        }
    }

    /// An under-provisioned set — value beyond the `k - 2` range — is reported
    /// as unattributable, not silently "corrected". The reason must offer both
    /// explanations, because the residues do not distinguish them.
    #[test]
    fn an_out_of_range_value_is_reported_not_corrected() {
        let v = a25();
        // 140 digits needs 15 of these 31-bit primes; 6 give a range of 6 - 2 =
        // 4 primes = 38 digits.
        let set = set_for(&v, 6);
        match set.check().expect("valid set") {
            Verdict::Unattributable { candidates, reason } => {
                assert!(candidates.is_empty());
                assert!(
                    reason.contains("two or more residues are corrupt"),
                    "{reason}"
                );
                assert!(reason.contains("under-provisioned"), "{reason}");
                assert!(reason.contains("cannot separate"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// The `V < R` hypothesis is not checkable from the residues, and this is
    /// the witness: a set with **no fault in it at all** reported as a located
    /// single fault, because its value is past the `k - 2` range.
    ///
    /// Three tiny primes make it exact rather than probable. `R` is the
    /// smallest prime alone, `5`; the value `81` is past it; and `81 mod 77 = 4`
    /// is the one exclusion that lands back inside, so index 0 is "located"
    /// and `4` is offered as the "corrected" value. Nothing is wrong with the
    /// set — every residue really is `81` reduced. Only the provisioning is.
    #[test]
    fn an_under_provisioned_clean_set_looks_exactly_like_a_single_fault() {
        let r = |prime: u64, value: u64| Residue {
            prime,
            value,
            label: String::new(),
        };
        let clean = RnsSet::new(vec![r(5, 81 % 5), r(7, 81 % 7), r(11, 81 % 11)]);
        assert_eq!(clean.range(), Big::from_u64(5));
        match clean.check().expect("valid set") {
            Verdict::Located {
                index,
                prime,
                value,
                ..
            } => {
                assert_eq!((index, prime), (0, 5));
                assert_eq!(value, Big::from_u64(4), "the 'correction' of a clean set");
            }
            other => panic!("an under-provisioned clean set gave {other:?}"),
        }

        // Provisioned for the value — `k - 2` primes covering 81 — the same
        // value is consistent, which is the whole difference between the two
        // outcomes: the choice of `k`, made before the run.
        let provisioned = RnsSet::new(vec![
            r(5, 81 % 5),
            r(7, 81 % 7),
            r(11, 81 % 11),
            r(13, 81 % 13),
            r(17, 81 % 17),
        ]);
        assert!(Big::from_u64(81) < provisioned.range());
        match provisioned.check().expect("valid set") {
            Verdict::Consistent { value } => assert_eq!(value, Big::from_u64(81)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn malformed_sets_are_rejected() {
        let two = RnsSet::new(vec![
            Residue {
                prime: 2_147_483_647,
                value: 1,
                label: String::new(),
            },
            Residue {
                prime: 2_147_483_629,
                value: 1,
                label: String::new(),
            },
        ]);
        assert!(two.check().unwrap_err().contains("at least 3"));

        let dup = RnsSet::new(vec![
            Residue {
                prime: 2_147_483_647,
                value: 1,
                label: String::new(),
            },
            Residue {
                prime: 2_147_483_647,
                value: 1,
                label: String::new(),
            },
            Residue {
                prime: 2_147_483_629,
                value: 1,
                label: String::new(),
            },
        ]);
        assert!(dup.check().unwrap_err().contains("repeated prime"));

        let unreduced = RnsSet::new(vec![
            Residue {
                prime: 7,
                value: 9,
                label: String::new(),
            },
            Residue {
                prime: 11,
                value: 1,
                label: String::new(),
            },
            Residue {
                prime: 13,
                value: 1,
                label: String::new(),
            },
        ]);
        assert!(unreduced.check().unwrap_err().contains("not reduced"));
    }

    #[test]
    fn the_residue_file_format_round_trips() {
        let text = "# a(25)\n2147483647 1723192222 m2run-a25\n\n2147483629 2106190305\n";
        let set = parse_residue_file(text).expect("parses");
        assert_eq!(set.residues.len(), 2);
        assert_eq!(set.residues[0].prime, 2_147_483_647);
        assert_eq!(set.residues[0].value, 1_723_192_222);
        assert_eq!(set.residues[0].label, "m2run-a25");
        assert_eq!(set.residues[1].label, "");
    }

    /// The engine's own measured residues for `a(24)` and `a(25)` must be the
    /// ones the b-file value reduces to — the check `tools/m3_rns_demo.sh`
    /// runs on the command line, pinned here so it stays green.
    #[test]
    fn the_measured_residues_match_the_b_file() {
        let a24 = Big::from_dec_str(
            "554354293552374770099143184890614379306903799709643313325569586464\
             84008407334885544566386924020875711242060085408513482933945720",
        )
        .unwrap();
        assert_eq!(a24.rem_small(2_147_483_647), 841_092_703);
        assert_eq!(a24.rem_small(2_147_483_629), 1_116_629_549);
        let a25 = a25();
        assert_eq!(a25.rem_small(2_147_483_647), 1_723_192_222);
        assert_eq!(a25.rem_small(2_147_483_629), 2_106_190_305);
    }
}

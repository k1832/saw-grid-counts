//! Weight types carried by the frontier DP.
//!
//! The DP only ever adds weights together (every transition has weight 1), so a
//! weight needs nothing beyond `zero`, `one` and `+=`.

use std::fmt;

/// A commutative-monoid weight: the DP starts at [`Weight::one`] and only adds.
pub trait Weight: Clone + Default + PartialEq + Eq + fmt::Display {
    fn one() -> Self;
    fn add_assign(&mut self, other: &Self);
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

    pub fn value(self) -> u64 {
        self.0
    }
}

impl Weight for Mp61 {
    fn one() -> Self {
        Mp61(1)
    }

    fn add_assign(&mut self, other: &Self) {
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
    fn one() -> Self {
        1
    }

    fn add_assign(&mut self, other: &Self) {
        *self = self
            .checked_add(*other)
            .expect("u128 weight overflow; use U256 for N >= 13");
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
}

impl Weight for U256 {
    fn one() -> Self {
        U256([1, 0, 0, 0])
    }

    fn add_assign(&mut self, other: &Self) {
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
        x.add_assign(&U256::from_u128(b));
        assert_eq!(x.to_string(), (a + b).to_string());
    }

    #[test]
    fn mp61_wraps() {
        let mut x = Mp61::new(P61 - 1);
        x.add_assign(&Mp61::one());
        assert_eq!(x.value(), 0);
        x.add_assign(&Mp61::new(5));
        assert_eq!(x.value(), 5);
    }
}

//! Motzkin numbers and the closed-form state counts they give the M0b encoding.
//!
//! Iwashita et al. (TCS-TR-A-13-64 §3.1, eq. 1-4) observe that valid compact
//! frontier codes biject with Motzkin-style lattice routes, so the state space
//! has an exact closed form:
//!
//! ```text
//! main states of width w      = M_{w+1} - M_w
//! blocked states of width w   = M_w     - M_{w-1}
//! total                       = M_{w+1} - M_{w-1}
//! ```
//!
//! That makes the size of the count array a *checkable* quantity: any encoding
//! or transition bug that invents or loses states trips the assertion.

/// `M_k`, from the recurrence `M_k = ((2k+1) M_{k-1} + 3(k-1) M_{k-2}) / (k+2)`.
pub fn motzkin(k: usize) -> u128 {
    let mut prev = 1u128; // M_0
    let mut cur = 1u128; // M_1
    if k == 0 {
        return prev;
    }
    for i in 2..=k {
        let next = ((2 * i as u128 + 1) * cur + 3 * (i as u128 - 1) * prev) / (i as u128 + 2);
        prev = cur;
        cur = next;
    }
    cur
}

/// Number of valid width-`width` codes whose height path starts at `h0`, stays
/// non-negative and ends at 0.
///
/// Equals `M_{width+1} - M_width` for `h0 = 1`; the transfer-matrix form below
/// also covers the `h0 = 2` family the sweep uses once the far terminal enters
/// the frontier.
pub fn code_count(width: usize, h0: usize) -> u64 {
    if h0 > width {
        return u64::from(width == 0 && h0 == 0);
    }
    // dp[h] = number of ways to reach height 0 from height h in the steps seen
    // so far. A `.` keeps h, a `(` raises it, a `)` lowers it (needs h >= 1).
    let mut dp = vec![0u64; width + 2];
    let mut next = vec![0u64; width + 2];
    dp[0] = 1;
    for _ in 0..width {
        for h in 0..=width {
            let mut acc = dp[h] + dp[h + 1];
            if h > 0 {
                acc += dp[h - 1];
            }
            next[h] = acc;
        }
        std::mem::swap(&mut dp, &mut next);
    }
    dp[h0]
}

/// Size of the per-layer count array: main states plus, when the layer carries
/// a blocked-candidate slot, the blocked sub-space.
pub fn layer_space(width: usize, h0: usize, has_blocked_slot: bool) -> u64 {
    code_count(width, h0)
        + if has_blocked_slot {
            code_count(width - 1, h0)
        } else {
            0
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motzkin_prefix() {
        let expected: [u128; 14] = [
            1, 1, 2, 4, 9, 21, 51, 127, 323, 835, 2188, 5798, 15511, 41835,
        ];
        for (k, &m) in expected.iter().enumerate() {
            assert_eq!(motzkin(k), m, "M_{k}");
        }
    }

    #[test]
    fn closed_form_state_counts() {
        for w in 1..=20usize {
            assert_eq!(
                u128::from(code_count(w, 1)),
                motzkin(w + 1) - motzkin(w),
                "main states, width {w}"
            );
            assert_eq!(
                u128::from(layer_space(w, 1, true)),
                motzkin(w + 1) - motzkin(w - 1),
                "total states, width {w}"
            );
            // `h0 = 0` — the cycle problem's family — has no unmatched `)` at
            // all, so its codes are exactly the Motzkin paths of that width and
            // the layer array is about half the `h0 = 1` one.
            assert_eq!(
                u128::from(code_count(w, 0)),
                motzkin(w),
                "cycle main states, width {w}"
            );
            assert_eq!(
                u128::from(layer_space(w, 0, true)),
                motzkin(w) + motzkin(w - 1),
                "cycle total states, width {w}"
            );
        }
    }

    /// The array sizes of Iwashita et al.'s closed form (TCS-TR-A-13-64, eq. 4)
    /// for the widths we can reach.
    #[test]
    fn matches_literature_table() {
        for (vertices, total) in [
            (5usize, 42u128),
            (7, 272),
            (9, 1865),
            (11, 13323),
            (12, 36037),
        ] {
            assert_eq!(u128::from(layer_space(vertices, 1, true)), total);
        }
    }

    /// The two-terminal (`h0 = 2`) family overtakes the one-terminal family at
    /// width 8 and grows towards 1.5x it, since the count of paths ending at
    /// height `h` scales like `h + 1`. That is why `engine2` keeps the whole
    /// sweep at `h0 = 1` unless the differential gate asks otherwise.
    #[test]
    fn h0_two_family_overtakes_at_width_eight() {
        for w in 2..=7usize {
            assert!(code_count(w, 2) < code_count(w, 1), "width {w}");
        }
        for w in 9..=20usize {
            let (a, b) = (layer_space(w, 1, true), layer_space(w, 2, true));
            assert!(b > a, "width {w}");
            assert!(b < a + a / 2, "width {w}: ratio already past 1.5");
        }
        assert_eq!(layer_space(9, 1, true), 1865);
        assert_eq!(layer_space(9, 2, true), 1940);
    }
}

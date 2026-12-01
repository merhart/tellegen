//! The third and fourth power of a number, rounded to the nearest float.
//!
//! OCHRE writes `T ** 4` in its radiation balance and PsychroLib
//! `math.pow(T, 3)` in its saturation pressure, both of which call the
//! platform's `pow`. That function is general and slow, and platforms
//! differ in its last bit: glibc's is off the nearest float in one call of
//! about 1200, the one a WebAssembly build links more often. A product
//! carried out exactly and rounded once is three times as fast and the
//! same everywhere; it equals glibc's `pow` wherever that rounds
//! correctly.
//!
//! The products are exact by T. J. Dekker's splitting ("A floating-point
//! technique for extending the available precision", Numerische Mathematik
//! 18, 1971), which needs no fused multiply-add.

/// 2^27 + 1: splits a float into two halves of 26 bits.
const SPLITTER: f64 = 134_217_729.0;

/// Outside these magnitudes the halves could overflow or underflow, and the
/// platform's `pow` is used. Temperatures are far inside.
const EXACT: std::ops::Range<f64> = 1e-60..1e60;

/// `a` as a high and a low half that sum to it exactly.
fn split(a: f64) -> (f64, f64) {
    let t = SPLITTER * a;
    let high = t - (t - a);
    (high, a - high)
}

/// The product `a * b` as a float and the exact error of that float.
fn two_product(a: f64, b: f64) -> (f64, f64) {
    let product = a * b;
    let (a_high, a_low) = split(a);
    let (b_high, b_low) = split(b);
    let error = ((a_high * b_high - product) + a_high * b_low + a_low * b_high) + a_low * b_low;
    (product, error)
}

/// `x` cubed, rounded to the nearest float.
pub fn cube(x: f64) -> f64 {
    if !EXACT.contains(&x.abs()) {
        return x.powf(3.0);
    }
    let (square, square_error) = two_product(x, x);
    let (cube, cube_error) = two_product(square, x);
    cube + (cube_error + square_error * x)
}

/// `x` to the fourth power, rounded to the nearest float.
pub fn fourth(x: f64) -> f64 {
    if !EXACT.contains(&x.abs()) {
        return x.powf(4.0);
    }
    let (square, square_error) = two_product(x, x);
    let (fourth, fourth_error) = two_product(square, square);
    fourth + (fourth_error + 2.0 * (square * square_error))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sequence of floats without a pattern: xorshift.
    fn sequence(seed: u64, n: usize) -> impl Iterator<Item = u64> {
        let mut state = seed;
        (0..n).map(move |_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        })
    }

    #[test]
    fn powers_of_integers_round_as_integer_arithmetic_does() {
        // A whole number below 2^26 has an exact fourth power below 2^104,
        // and one below 2^40 an exact cube below 2^120; converting those to
        // a float rounds to the nearest. A power of two scales both sides
        // exactly, which covers fractions.
        #[allow(clippy::cast_precision_loss)]
        for bits in sequence(0x9E37_79B9_7F4A_7C15, 200_000) {
            let m = bits >> 38;
            let exact = u128::from(m).pow(4) as f64;
            assert_eq!(fourth(m as f64), exact, "{m}^4");
            let scale = 2.0_f64.powi(-17);
            assert_eq!(
                fourth(m as f64 * scale),
                exact * scale.powi(4),
                "{m}^4 scaled"
            );

            let m = bits >> 24;
            let exact = u128::from(m).pow(3) as f64;
            assert_eq!(cube(m as f64), exact, "{m}^3");
            assert_eq!(cube(-(m as f64)), -exact, "-{m}^3");
            assert_eq!(
                cube(m as f64 * scale),
                exact * scale.powi(3),
                "{m}^3 scaled"
            );
        }
    }

    #[test]
    fn powers_stay_within_a_rounding_step_of_the_platforms() {
        let mut different = 0;
        let n = 200_000;
        #[allow(clippy::cast_precision_loss)]
        for bits in sequence(0x2545_F491_4F6C_DD1D, n) {
            // Temperatures in kelvin, where the powers are used.
            let x = 170.0 + 310.0 * ((bits >> 11) as f64 / (1_u64 << 53) as f64);
            for (here, platform) in [(cube(x), x.powf(3.0)), (fourth(x), x.powf(4.0))] {
                let step = platform * f64::EPSILON;
                assert!(
                    (here - platform).abs() <= step,
                    "{x}: {here} and {platform}"
                );
                different += usize::from(here != platform);
            }
        }
        // A platform's `pow` is right almost always.
        assert!(different * 100 < n, "{different} of {n} differ");
    }

    #[test]
    fn values_out_of_range_go_to_the_platform() {
        assert_eq!(cube(0.0), 0.0);
        assert_eq!(fourth(0.0), 0.0);
        assert!(fourth(f64::NAN).is_nan());
        assert_eq!(cube(f64::NEG_INFINITY), f64::NEG_INFINITY);
        assert_eq!(fourth(1e80), f64::INFINITY);
    }
}

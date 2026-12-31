//! RBJ cookbook biquad design + Transposed Direct Form II processing.
//! The engine filters with these coefficients in its render loop.

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterKind {
    LowShelf,
    HighShelf,
    Peaking,
    LowPass,
    HighPass,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// Normalized (a0 = 1) coefficients.
pub fn biquad_coeffs(
    kind: FilterKind,
    frequency_hz: f64,
    sample_rate: f64,
    gain_db: f64,
    q: f64,
) -> Result<BiquadCoeffs, String> {
    if !(frequency_hz > 0.0 && frequency_hz < sample_rate / 2.0) {
        return Err(format!("frequency_hz must be within (0, {}), got {frequency_hz}", sample_rate / 2.0));
    }
    if !(q > 0.0) {
        return Err(format!("Q must be > 0, got {q}"));
    }
    let w0 = 2.0 * std::f64::consts::PI * frequency_hz / sample_rate;
    let cos = w0.cos();
    let sin = w0.sin();
    let a = 10f64.powf(gain_db / 40.0); // sqrt of the linear power gain
    let (b0, b1, b2, a0, a1, a2) = match kind {
        FilterKind::LowShelf | FilterKind::HighShelf => {
            // Slope S = 1 (Butterworth): (A + 1/A)(1/S - 1) + 2 = 2 for any A.
            let alpha = (sin / 2.0) * std::f64::consts::SQRT_2;
            let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
            if kind == FilterKind::LowShelf {
                let a0 = a + 1.0 + (a - 1.0) * cos + two_sqrt_a_alpha;
                let a1 = -2.0 * (a - 1.0 + (a + 1.0) * cos);
                let a2 = a + 1.0 + (a - 1.0) * cos - two_sqrt_a_alpha;
                (
                    a * (a + 1.0 - (a - 1.0) * cos + two_sqrt_a_alpha),
                    2.0 * a * (a - 1.0 - (a + 1.0) * cos),
                    a * (a + 1.0 - (a - 1.0) * cos - two_sqrt_a_alpha),
                    a0,
                    a1,
                    a2,
                )
            } else {
                // HighShelf mirrors the denominator (Audio-EQ-Cookbook); reusing the
                // low-shelf poles flattens the curve around A^2/2.
                let a0 = a + 1.0 - (a - 1.0) * cos + two_sqrt_a_alpha;
                let a1 = 2.0 * (a - 1.0 - (a + 1.0) * cos);
                let a2 = a + 1.0 - (a - 1.0) * cos - two_sqrt_a_alpha;
                (
                    a * (a + 1.0 + (a - 1.0) * cos + two_sqrt_a_alpha),
                    -2.0 * a * (a - 1.0 + (a + 1.0) * cos),
                    a * (a + 1.0 + (a - 1.0) * cos - two_sqrt_a_alpha),
                    a0,
                    a1,
                    a2,
                )
            }
        }
        FilterKind::Peaking => {
            let alpha = sin / (2.0 * q);
            (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            )
        }
        FilterKind::LowPass => {
            let alpha = sin / (2.0 * q);
            (
                (1.0 - cos) / 2.0,
                1.0 - cos,
                (1.0 - cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            )
        }
        FilterKind::HighPass => {
            let alpha = sin / (2.0 * q);
            (
                (1.0 + cos) / 2.0,
                -(1.0 + cos),
                (1.0 + cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            )
        }
    };
    Ok(BiquadCoeffs { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 })
}

/// |H(e^jw)| in dB — the analytic response of the coefficients.
pub fn biquad_response_db(coeffs: &BiquadCoeffs, freq_hz: f64, sample_rate: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq_hz / sample_rate;
    let (cw, sw) = (w.cos(), w.sin());
    let (c2w, s2w) = ((2.0 * w).cos(), (2.0 * w).sin());
    let num_re = coeffs.b0 + coeffs.b1 * cw + coeffs.b2 * c2w;
    let num_im = -(coeffs.b1 * sw + coeffs.b2 * s2w);
    let den_re = 1.0 + coeffs.a1 * cw + coeffs.a2 * c2w;
    let den_im = -(coeffs.a1 * sw + coeffs.a2 * s2w);
    let num = num_re.hypot(num_im);
    let den = den_re.hypot(den_im);
    if den == 0.0 {
        return f64::INFINITY;
    }
    20.0 * (num / den).log10()
}

/// One channel of TDF2 state.
#[derive(Debug, Clone, Copy, Default)]
pub struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    pub fn process(&mut self, coeffs: &BiquadCoeffs, input: f64) -> f64 {
        let out = coeffs.b0 * input + self.z1;
        self.z1 = coeffs.b1 * input - coeffs.a1 * out + self.z2;
        self.z2 = coeffs.b2 * input - coeffs.a2 * out;
        out
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 44_100.0;

    #[test]
    fn lowshelf_boosts_lows_and_leaves_highs_flat() {
        let c = biquad_coeffs(FilterKind::LowShelf, 120.0, SR, 6.0, 0.7).unwrap();
        // A S=1 shelf reaches its full gain only far below fc; 60 Hz = half an
        // octave under 120 Hz already carries ~5.6 of the 6 dB.
        assert!((biquad_response_db(&c, 60.0, SR) - 6.0).abs() < 0.5);
        assert!(biquad_response_db(&c, 1000.0, SR).abs() < 0.3);
        assert!(biquad_response_db(&c, 10_000.0, SR).abs() < 0.3);
    }

    #[test]
    fn highshelf_and_kill_behave() {
        let c = biquad_coeffs(FilterKind::HighShelf, 4500.0, SR, -60.0, 0.7).unwrap();
        assert!(biquad_response_db(&c, 15_000.0, SR) < -55.0);
        assert!(biquad_response_db(&c, 10_000.0, SR) < -40.0);
        assert!(biquad_response_db(&c, 500.0, SR).abs() < 1.0);
        // lowshelf kill: 80 Hz drops hard, 1 kHz stays close to flat
        let kill = biquad_coeffs(FilterKind::LowShelf, 120.0, SR, -60.0, 0.7).unwrap();
        assert!(biquad_response_db(&kill, 80.0, SR) < -30.0);
        assert!(biquad_response_db(&kill, 1000.0, SR).abs() < 1.0);
    }

    #[test]
    fn peaking_lifts_only_its_band() {
        let c = biquad_coeffs(FilterKind::Peaking, 1000.0, SR, 6.0, 1.0).unwrap();
        assert!((biquad_response_db(&c, 1000.0, SR) - 6.0).abs() < 0.2);
        assert!(biquad_response_db(&c, 100.0, SR).abs() < 0.2);
        assert!(biquad_response_db(&c, 10_000.0, SR).abs() < 0.2);
    }

    #[test]
    fn lp_and_hp_cutoffs() {
        let lp = biquad_coeffs(FilterKind::LowPass, 1000.0, SR, 0.0, 0.707).unwrap();
        assert!(biquad_response_db(&lp, 100.0, SR).abs() < 0.3);
        assert!(biquad_response_db(&lp, 10_000.0, SR) < -18.0);
        let hp = biquad_coeffs(FilterKind::HighPass, 1000.0, SR, 0.0, 0.707).unwrap();
        assert!(biquad_response_db(&hp, 100.0, SR) < -18.0);
        assert!(biquad_response_db(&hp, 10_000.0, SR).abs() < 0.3);
    }

    #[test]
    fn rejects_out_of_range_designs() {
        assert!(biquad_coeffs(FilterKind::Peaking, 30_000.0, SR, 0.0, 1.0).is_err());
        assert!(biquad_coeffs(FilterKind::Peaking, 1000.0, SR, 0.0, 0.0).is_err());
    }

    #[test]
    fn stateful_processing_matches_the_analytic_response() {
        // Feed a 1 kHz sine through the 6 dB peaking filter; output amplitude
        // should grow by ~1.995x after settling.
        let c = biquad_coeffs(FilterKind::Peaking, 1000.0, SR, 6.0, 1.0).unwrap();
        let mut state = BiquadState::default();
        let mut samples = Vec::with_capacity(4410);
        for i in 0..4410 {
            let x = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / SR).sin();
            samples.push(state.process(&c, x));
        }
        let tail = &samples[2205..];
        let out_peak = tail.iter().map(|s| s.abs()).fold(0.0f64, f64::max);
        let expected = 10f64.powf(6.0 / 20.0);
        assert!((out_peak - expected).abs() / expected < 0.05, "got {out_peak}, expected {expected}");
    }
}

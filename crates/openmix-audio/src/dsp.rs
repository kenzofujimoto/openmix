//! Pure mixer maths: dB <-> gain, EQ knob law, crossfader curves, limiter and
//! soft-clip setup. Shared with the UI (meter scales, fader positions).

pub const SILENCE_DB: f32 = -144.0;
/// Pitch fader travel, +/- 8 % like a CDJ in the wide range.
pub const PITCH_MAX_PERCENT: f64 = 8.0;
/// EQ boost/cut limits: hard-kill down, +6 dB up (Rekordbox knob law).
pub const EQ_BOOST_DB: f32 = 6.0;
pub const EQ_KILL_DB: f32 = -60.0;

pub const EQ_LOW_HZ: f32 = 120.0;
pub const EQ_MID_HZ: f32 = 1000.0;
pub const EQ_HIGH_HZ: f32 = 4500.0;
pub const EQ_MID_Q: f32 = 0.7;

pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.min(max).max(min)
}

pub fn clamp01(value: f64) -> f64 {
    clamp(value, 0.0, 1.0)
}

/// 0 dB -> 1.0, silence/invalid -> 0.
pub fn db_to_gain(db: f32) -> f32 {
    if !db.is_finite() || db <= SILENCE_DB {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

pub fn gain_to_db(gain: f32) -> f32 {
    if !gain.is_finite() || gain <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * gain.log10()
    }
}

/// EQ knob law: knob in [-1, 1]. Below zero it sweeps fast to a hard kill
/// (-60 dB at -1); above zero up to +6 dB of boost.
pub fn eq_knob_to_db(knob: f32) -> f32 {
    let k = knob.clamp(-1.0, 1.0);
    if k >= 0.0 {
        k * EQ_BOOST_DB
    } else {
        k * -EQ_KILL_DB
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossfaderCurve {
    Linear,
    /// Equal power: g_a^2 + g_b^2 = 1, perceived loudness stays flat.
    ConstantPower,
    /// Both decks at unity across the middle; hard entry/exit (clip protection
    /// is the master limiter's job, like hardware).
    SharpestCut,
}

/// Deck gains for fader position `x` in [0, 1] (0 = deck A alone, 1 = deck B).
pub fn crossfader_gains(x: f64, curve: CrossfaderCurve) -> (f64, f64) {
    let t = clamp01(x);
    match curve {
        CrossfaderCurve::Linear => (1.0 - t, t),
        CrossfaderCurve::ConstantPower => {
            let angle = t * std::f64::consts::FRAC_PI_2;
            (angle.cos(), angle.sin())
        }
        CrossfaderCurve::SharpestCut => (clamp01(2.0 * (1.0 - t)), clamp01(2.0 * t)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterSettings {
    pub threshold_db: f32,
    pub knee_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

/// Conservative DJ master limiter: catches hot mixes before the DAC clips.
pub const DEFAULT_LIMITER: LimiterSettings = LimiterSettings {
    threshold_db: -1.0,
    knee_db: 6.0,
    ratio: 12.0,
    attack_ms: 3.0,
    release_ms: 150.0,
};

impl LimiterSettings {
    pub fn validate(self) -> Result<Self, String> {
        if !(self.threshold_db <= 0.0) {
            return Err(format!("limiter threshold_db must be <= 0, got {}", self.threshold_db));
        }
        if !(self.knee_db >= 0.0 && self.knee_db <= 40.0) {
            return Err(format!("limiter knee_db must be within [0, 40], got {}", self.knee_db));
        }
        if !(self.ratio >= 1.0 && self.ratio <= 20.0) {
            return Err(format!("limiter ratio must be within [1, 20], got {}", self.ratio));
        }
        if !(self.attack_ms >= 0.0 && self.release_ms > 0.0) {
            return Err("limiter attack must be >= 0 and release > 0".to_string());
        }
        Ok(self)
    }

    /// Soft-knee gain reduction, dB at `level_db`.
    pub fn gain_reduction_db(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        if over <= 0.0 {
            return 0.0;
        }
        let ramp = if self.knee_db > 0.0 && over < self.knee_db {
            (over * over) / (2.0 * self.knee_db)
        } else {
            over - self.knee_db / 2.0
        };
        (1.0 - 1.0 / self.ratio.max(1.0)) * ramp.max(0.0)
    }
}

/// Soft-knee saturation curve sampled over x in [-1, 1]: identity below
/// `knee`, tanh roll-off above, so the chain stays transparent for normal
/// levels and can only approach (never exceed) full scale.
pub fn soft_clip_curve(points: usize, knee: f32) -> Vec<f32> {
    assert!(points >= 3, "curve points must be >= 3");
    let knee = knee.clamp(0.1, 0.95);
    (0..points)
        .map(|i| {
            let x = (2.0 * i as f32) / (points as f32 - 1.0) - 1.0;
            let ax = x.abs();
            let y = if ax <= knee {
                ax
            } else {
                knee + (1.0 - knee) * ((ax - knee) / (1.0 - knee)).tanh()
            };
            y.copysign(x)
        })
        .collect()
}

/// Evaluate the soft-clip curve at `x` (linear interpolation, clamped input).
pub fn soft_clip(curve: &[f32], x: f32) -> f32 {
    if curve.is_empty() {
        return x.clamp(-1.0, 1.0);
    }
    let x = x.clamp(-1.0, 1.0);
    let at = ((x + 1.0) * 0.5) * (curve.len() as f32 - 1.0);
    let i0 = at.floor() as usize;
    let i1 = (i0 + 1).min(curve.len() - 1);
    curve[i0] + (curve[i1] - curve[i0]) * (at - i0 as f32)
}

pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().map(|s| s.abs()).fold(0.0f32, f32::max)
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Goertzel magnitude at `freq_hz`: how much of that frequency a block holds.
/// Proves stem isolation without an FFT dependency.
pub fn tone_energy(samples: &[f32], freq_hz: f32, sample_rate: f32) -> f32 {
    assert!(freq_hz > 0.0 && freq_hz < sample_rate / 2.0, "freq must be within (0, nyquist)");
    let omega = 2.0 * std::f32::consts::PI * freq_hz / sample_rate;
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for sample in samples {
        let s0 = sample + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let norm = 2.0 / samples.len().max(1) as f32;
    norm * (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_gain_round_trip() {
        assert!((db_to_gain(0.0) - 1.0).abs() < 1e-7);
        assert_eq!(db_to_gain(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_gain(-200.0), 0.0);
        assert!((db_to_gain(-6.0) - 0.501_187_2).abs() < 1e-5);
        assert!((gain_to_db(db_to_gain(-12.0)) + 12.0).abs() < 1e-4);
        assert_eq!(gain_to_db(0.0), f32::NEG_INFINITY);
    }

    #[test]
    fn eq_knob_law() {
        assert!((eq_knob_to_db(1.0) - 6.0).abs() < 1e-6);
        assert!((eq_knob_to_db(-1.0) + 60.0).abs() < 1e-6);
        assert!((eq_knob_to_db(0.0)).abs() < 1e-6);
        // monotonic and continuous through zero
        assert!(eq_knob_to_db(-0.01) < 0.0 && eq_knob_to_db(0.01) > 0.0);
        assert!(eq_knob_to_db(-2.0) == eq_knob_to_db(-1.0)); // clamped
    }

    #[test]
    fn crossfader_curves() {
        let (a, b) = crossfader_gains(0.0, CrossfaderCurve::ConstantPower);
        assert!((a - 1.0).abs() < 1e-7 && b.abs() < 1e-7);
        let (a, b) = crossfader_gains(1.0, CrossfaderCurve::ConstantPower);
        assert!(a.abs() < 1e-7 && (b - 1.0).abs() < 1e-7);
        // equal power identity at every position
        for i in 0..=20 {
            let x = i as f64 / 20.0;
            let (a, b) = crossfader_gains(x, CrossfaderCurve::ConstantPower);
            assert!((a * a + b * b - 1.0).abs() < 1e-9, "x={x}");
        }
        let (a, b) = crossfader_gains(0.5, CrossfaderCurve::Linear);
        assert!((a - 0.5).abs() < 1e-12 && (b - 0.5).abs() < 1e-12);
        let (a, b) = crossfader_gains(0.5, CrossfaderCurve::SharpestCut);
        assert!((a - 1.0).abs() < 1e-12 && (b - 1.0).abs() < 1e-12);
        let (a, b) = crossfader_gains(0.9, CrossfaderCurve::SharpestCut);
        assert!(a < 0.25 && (b - 1.0).abs() < 1e-12);
        // out of range positions clamp instead of NaN
        let (a, b) = crossfader_gains(2.0, CrossfaderCurve::ConstantPower);
        assert!(a.abs() < 1e-7 && (b - 1.0).abs() < 1e-7);
    }

    #[test]
    fn limiter_curve_and_validation() {
        let limiter = DEFAULT_LIMITER;
        assert!(limiter.validate().is_ok());
        assert_eq!(limiter.gain_reduction_db(-20.0), 0.0);
        assert_eq!(limiter.gain_reduction_db(limiter.threshold_db), 0.0);
        // quadratic inside the knee, linear above
        let small = limiter.gain_reduction_db(limiter.threshold_db + 1.0);
        let big = limiter.gain_reduction_db(limiter.threshold_db + 11.0);
        assert!(small > 0.0 && small < big);
        let above_knee = limiter.gain_reduction_db(limiter.threshold_db + 20.0);
        let expected = (1.0 - 1.0 / 12.0) * (20.0 - 3.0);
        assert!((above_knee - expected).abs() < 1e-3, "{above_knee} vs {expected}");
        assert!(LimiterSettings { threshold_db: 2.0, ..DEFAULT_LIMITER }.validate().is_err());
        assert!(LimiterSettings { ratio: 0.5, ..DEFAULT_LIMITER }.validate().is_err());
        assert!(LimiterSettings { release_ms: 0.0, ..DEFAULT_LIMITER }.validate().is_err());
    }

    #[test]
    fn soft_clip_bounds_output() {
        let curve = soft_clip_curve(2049, 0.8);
        assert_eq!(curve.len(), 2049);
        assert!(soft_clip(&curve, 0.0).abs() < 1e-6);
        // transparent below the knee, saturating but never reaching hard clip
        assert!((soft_clip(&curve, 0.5) - 0.5).abs() < 1e-3);
        assert!(soft_clip(&curve, 1.0) <= 1.0 && soft_clip(&curve, 1.0) > 0.9);
        assert!(soft_clip(&curve, 0.9) < 0.95);
        // monotonic and odd-symmetric
        assert!(soft_clip(&curve, 0.2) > soft_clip(&curve, 0.1));
        assert!((soft_clip(&curve, -0.3) + soft_clip(&curve, 0.3)).abs() < 1e-6);
        assert_eq!(soft_clip(&curve, 5.0), soft_clip(&curve, 1.0)); // clamped input
    }

    #[test]
    fn meters_measure_tones() {
        let sr = 44_100.0;
        let mut tone = vec![0.0f32; 4096];
        for (i, sample) in tone.iter_mut().enumerate() {
            *sample = 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr).sin();
        }
        assert!(tone_energy(&tone, 1000.0, sr) > 0.4);
        assert!(tone_energy(&tone, 100.0, sr) < 0.02);
        assert!((peak(&tone) - 0.5).abs() < 1e-3);
        assert!((rms(&tone) - 0.5 / (2.0f32).sqrt()).abs() < 0.02);
        assert_eq!(peak(&[]), 0.0);
        assert_eq!(rms(&[]), 0.0);
    }
}

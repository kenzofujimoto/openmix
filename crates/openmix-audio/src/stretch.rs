//! WSOLA time-stretcher: the key-lock engine.
//!
//! Overlap-add with correlation-aligned segments. The deck feeds input frames
//! at `rate * output` ratio and reads back exactly `output` frames, so tempo
//! follows the pitch fader while the key stays put. When `rate == 1` the deck
//! bypasses this path entirely.
//!
//! Latency note: one analysis window (~46 ms at 2048/44.1k) of lookahead. For
//! a DJ that is far below the "feels laggy" threshold on headphones-only cue,
//! and this is exactly the trade hardware key-lock makes too.

use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct Wsola {
    window: usize,
    hop: usize,
    seek: usize,
    hann: Vec<f64>,
    /// Buffered input, absolute input index `front_idx` at the head.
    input: VecDeque<f64>,
    front_idx: i64,
    /// Placement of the last window (absolute input/output indices).
    last_in: i64,
    last_out: i64,
    /// Accumulated output samples not yet emitted; index 0 = `last_out + hop`?
    /// Simpler: `pending` starts at absolute output `pending_base`.
    pending: Vec<f64>,
    pending_base: i64,
    /// Window-weight sum aligned with `pending`: dividing by it makes the
    /// overlap-add exact for any hop (plain hann sums to ~2 at window/4).
    pending_w: Vec<f64>,
    /// Absolute output index of the next sample to emit.
    emit_at: i64,
    started: bool,
}

impl Default for Wsola {
    fn default() -> Self {
        Self::new(2048, 512, 512)
    }
}

impl Wsola {
    pub fn new(window: usize, hop: usize, seek: usize) -> Self {
        assert!(window >= 4 * hop && hop > 0 && seek >= 1, "window must be >= 4*hop");
        let hann = (0..window)
            .map(|i| {
                // periodic Hann
                0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / window as f64).cos())
            })
            .collect();
        Self {
            window,
            hop,
            seek,
            hann,
            input: VecDeque::new(),
            front_idx: 0,
            last_in: 0,
            last_out: -(hop as i64),
            pending: Vec::new(),
            pending_base: 0,
            pending_w: Vec::new(),
            emit_at: 0,
            started: false,
        }
    }

    /// Frames of lookahead the caller must keep available before `push` can
    /// make progress (window + seek). Feed more than `want * rate` by this much.
    pub fn lookahead(&self) -> usize {
        self.window + self.seek
    }

    /// Reset all state (deck seek/stop).
    pub fn reset(&mut self) {
        self.input.clear();
        self.front_idx = 0;
        self.last_out = -(self.hop as i64);
        self.pending.clear();
        self.pending_w.clear();
        self.pending_base = 0;
        self.emit_at = 0;
        self.started = false;
    }

    /// Feed consumed input (absolute frames already at `self.front_idx`).
    pub fn push(&mut self, samples: &[f32]) {
        self.input.extend(samples.iter().map(|s| *s as f64));
    }

    /// How much input has been permanently consumed (the deck's read pointer).
    pub fn consumed(&self) -> i64 {
        self.front_idx
    }

    /// Produce exactly `want` output frames, stretching the pushed input by
    /// `rate` (rate > 1 = faster playback, same key).
    pub fn process(&mut self, want: usize, rate: f64) -> Vec<f32> {
        let mut out = Vec::with_capacity(want);
        let target_abs = self.emit_at + want as i64;
        while (self.emit_at + self.pending.len() as i64 - self.pending_base) < target_abs {
            if !self.place_window(rate, target_abs) {
                break; // not enough input: caller must push more
            }
        }
        while out.len() < want {
            let idx = (self.emit_at - self.pending_base) as usize;
            let sample = match (self.pending.get(idx), self.pending_w.get(idx)) {
                (Some(s), Some(w)) if *w > 1e-6 => s / w,
                _ => 0.0,
            };
            self.emit_at += 1;
            // trim consumed prefix in bulk (starved output can run past the tail)
            if idx > self.window {
                let drop = (idx - self.window / 2).min(self.pending.len());
                self.pending.drain(..drop);
                self.pending_w.drain(..drop);
                self.pending_base += drop as i64;
            }
            out.push(sample as f32);
        }
        out
    }

    /// True when the input queue is exhausted and `want` cannot be met.
    pub fn starved(&self) -> bool {
        self.input.len() < self.window
    }

    fn place_window(&mut self, rate: f64, _target_abs: i64) -> bool {
        let available = self.front_idx + self.input.len() as i64;
        if self.started {
            let ideal = (self.last_in as f64 + self.hop as f64 * rate).round() as i64;
            let low = (ideal - self.seek as i64).max(self.front_idx);
            let high = (ideal + self.seek as i64).min(available - self.window as i64);
            if high < low {
                return false;
            }
            let chosen = self.best_placement(low, high, ideal);
            self.overlay(chosen, self.last_out + self.hop as i64);
            self.last_in = chosen;
            self.last_out += self.hop as i64;
            true
        } else if available >= self.window as i64 + self.front_idx {
            // first window: straight placement, no correlation
            self.overlay(self.front_idx, 0);
            self.last_in = self.front_idx;
            self.last_out = 0;
            self.started = true;
            true
        } else {
            false
        }
    }

    /// Maximize correlation between the overlap region of the candidate
    /// segment and the previously placed segment.
    ///
    /// Candidates are scanned OUTWARD from the ideal position and only a
    /// strictly better score moves the choice away from it: for a pure tone
    /// every shift by one period scores identically, and without this the
    /// first extreme candidate (ideal - seek) would win, silently changing
    /// the output rate.
    fn best_placement(&self, low: i64, high: i64, ideal: i64) -> i64 {
        let overlap = self.window - self.hop;
        let score = |p: i64| -> f64 {
            let mut s = 0.0;
            // the previously placed segment reads this output slot from
            // last_in + hop + k; the candidate placed now reads it from p + k.
            for k in 0..overlap {
                s += self.at(self.last_in + self.hop as i64 + k as i64) * self.at(p + k as i64);
            }
            s
        };
        let start = ideal.clamp(low, high);
        let mut best = start;
        let mut best_score = score(start);
        let mut delta = 1i64;
        while start - delta >= low || start + delta <= high {
            if start - delta >= low {
                let s = score(start - delta);
                if s > best_score {
                    best_score = s;
                    best = start - delta;
                }
            }
            if start + delta <= high {
                let s = score(start + delta);
                if s > best_score {
                    best_score = s;
                    best = start + delta;
                }
            }
            delta += 1;
        }
        best
    }

    fn overlay(&mut self, in_pos: i64, out_pos: i64) {
        let end = out_pos + self.window as i64;
        let needed = (end - self.pending_base).max(0) as usize;
        if self.pending.len() < needed {
            self.pending.resize(needed, 0.0);
            self.pending_w.resize(needed, 0.0);
        }
        // starved output can have advanced pending_base past this placement;
        // write only the part of the window that is still pending.
        let offset = out_pos - self.pending_base;
        let i0 = (-offset).max(0) as usize;
        for i in i0..self.window {
            let base = (offset + i as i64) as usize;
            let w = self.hann[i];
            self.pending[base] += self.at(in_pos + i as i64) * w;
            self.pending_w[base] += w;
        }
        // drop input older than the current placement minus the seek window
        let keep_from = (in_pos - self.seek as i64).max(self.front_idx);
        let drop = (keep_from - self.front_idx) as usize;
        if drop > 0 {
            self.input.drain(..drop);
            self.front_idx += drop as i64;
        }
    }

    fn at(&self, absolute: i64) -> f64 {
        let idx = absolute - self.front_idx;
        if idx < 0 || idx as usize >= self.input.len() {
            0.0
        } else {
            self.input[idx as usize]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 44_100.0;

    fn sine(seconds: f64, freq: f64, amp: f32) -> Vec<f32> {
        let n = (seconds * SR) as usize;
        (0..n)
            .map(|i| amp * (2.0 * std::f64::consts::PI * freq * i as f64 / SR).sin() as f32)
            .collect()
    }

    fn dominant_hz(samples: &[f32]) -> f64 {
        // zero-crossing estimate (upward), robust for pure tones
        let mut crossings = 0usize;
        for window in samples.windows(2) {
            if window[0] <= 0.0 && window[1] > 0.0 {
                crossings += 1;
            }
        }
        crossings as f64 * SR / samples.len() as f64
    }

    /// Goertzel amplitude at `freq` (matches `dsp::tone_energy`, f64 here).
    fn bin_energy(samples: &[f32], freq: f64) -> f64 {
        let omega = 2.0 * std::f64::consts::PI * freq / SR;
        let coeff = 2.0 * omega.cos();
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for sample in samples {
            let s0 = *sample as f64 + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        let norm = 2.0 / samples.len().max(1) as f64;
        norm * (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0).sqrt()
    }

    #[test]
    fn rate_one_is_passthrough() {
        let mut ws = Wsola::default();
        let tone = sine(0.2, 440.0, 0.6);
        ws.push(&tone);
        // WSOLA always keeps the final lookahead window unconsumed
        let want = tone.len() - ws.lookahead() - 512;
        let out = ws.process(want, 1.0);
        assert_eq!(out.len(), want);
        // energy preserved and pitch unchanged
        let in_rms = tone[..want].iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / want as f64;
        let out_rms = out.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / out.len() as f64;
        assert!((out_rms - in_rms).abs() / in_rms < 0.1, "rms in {in_rms} out {out_rms}");
        assert!((dominant_hz(&out[want / 2..]) - 440.0).abs() < 15.0);
    }

    #[test]
    fn speeds_up_without_moving_the_key() {
        let mut ws = Wsola::default();
        let tone = sine(1.0, 440.0, 0.6);
        ws.push(&tone);
        let want = (tone.len() as f64 / 1.08) as usize; // 8 % faster
        let out = ws.process(want, 1.08);
        assert_eq!(out.len(), want);
        let usable = &out[want / 3..(want - ws.lookahead()).max(want / 3 + 1)];
        // zero-cross counting smears under seam interference; the honest test
        // is spectral: 440 Hz must dominate the ±10 % neighbours.
        let e_center = bin_energy(usable, 440.0);
        let e_low = bin_energy(usable, 396.0);
        let e_high = bin_energy(usable, 484.0);
        assert!(e_center > 0.3, "440 Hz energy {e_center}");
        assert!(e_center > 3.0 * e_low.max(e_high), "pitch moved: {e_center} vs {e_low}/{e_high}");
        // and it really consumed the buffer faster than a passthrough would
        // (rate 1.0 leaves consumed ≈ want − lookahead; 1.08 leaves it above want):
        assert!(ws.consumed() > want as i64, "consumed {}", ws.consumed());
    }

    #[test]
    fn slows_down_without_moving_the_key() {
        let mut ws = Wsola::default();
        let tone = sine(1.0, 220.0, 0.6);
        ws.push(&tone);
        let want = (tone.len() as f64 * 1.08) as usize; // 8 % slower
        let out = ws.process(want, 1.0 / 1.08);
        assert_eq!(out.len(), want);
        let usable = &out[want / 3..(want - ws.lookahead()).max(want / 3 + 1)];
        let e_center = bin_energy(usable, 220.0);
        let e_low = bin_energy(usable, 198.0);
        let e_high = bin_energy(usable, 242.0);
        assert!(e_center > 0.3, "220 Hz energy {e_center}");
        assert!(e_center > 3.0 * e_low.max(e_high), "pitch moved: {e_center} vs {e_low}/{e_high}");
    }

    #[test]
    fn doubles_tempo_of_clicks() {
        // 10 clicks at 100 BPM (0.6 s apart), stretched at rate 2.0:
        // output duration should halve.
        let mut input = vec![0.0f32; (2.5 * SR) as usize];
        for c in 0..10 {
            let at = (0.4 * SR) as usize + c * (0.6 * SR) as usize;
            for i in 0..(0.01 * SR) as usize {
                if at + i < input.len() {
                    input[at + i] = 0.8 * (2.0 * std::f64::consts::PI * 5000.0 * i as f64 / SR).sin() as f32;
                }
            }
        }
        let mut ws = Wsola::default();
        ws.push(&input);
        let want = (input.len() as f64 / 2.0) as usize;
        let out = ws.process(want, 2.0);
        // click spacing: measure energy peaks distance via simple envelope
        let mut peaks = Vec::new();
        let block = 256;
        let mut i = 0;
        while i + block < out.len() {
            let e: f64 = out[i..i + block].iter().map(|s| (*s as f64) * (*s as f64)).sum();
            peaks.push((i, e));
            i += block;
        }
        let mean = peaks.iter().map(|(_, e)| e).sum::<f64>() / peaks.len() as f64;
        let loud: Vec<usize> = peaks.iter().filter(|(_, e)| *e > mean * 20.0).map(|(i, _)| *i).collect();
        // group consecutive blocks into click positions
        let mut positions = Vec::new();
        for idx in loud {
            match positions.last_mut() {
                Some(last) if idx - *last <= 2 * block => *last = idx,
                _ => positions.push(idx),
            }
        }
        assert!(positions.len() >= 2, "found {} clicks", positions.len());
        let spacing: Vec<f64> = positions.windows(2).map(|w| (w[1] - w[0]) as f64 / SR).collect();
        let avg = spacing.iter().sum::<f64>() / spacing.len() as f64;
        // original 0.6 s -> ~0.3 s at rate 2.0 (lenient on grouping)
        assert!((avg - 0.3).abs() < 0.08, "click spacing {avg}s, expected ~0.3s");
    }
}

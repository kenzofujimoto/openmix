//! Waveform peak extraction (roadmap step 5).
//!
//! Columns of (min, max, rms) computed from a decoded `AudioBuffer`. The JSON
//! cache file format and the `~/.openmix/waveforms/<trackid>.json` bookkeeping
//! live in `openmix-pipeline`; this module is the pure, testable core so the
//! UI can also recompute a view without touching the disk.

use crate::buffer::AudioBuffer;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveformColumn {
    pub min: f32,
    pub max: f32,
    /// Energy of the column, 0..1 — used for colour/height rendering.
    pub rms: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Waveform {
    pub columns: Vec<WaveformColumn>,
    pub sample_rate: u32,
    /// Source seconds per column.
    pub seconds_per_column: f64,
}

impl Waveform {
    pub fn duration(&self) -> f64 {
        self.seconds_per_column * self.columns.len() as f64
    }
}

/// Downmix to mono and bucket into `columns` peak pairs.
pub fn compute_peaks(buffer: &AudioBuffer, columns: usize) -> Waveform {
    let columns = columns.max(1);
    let frames = buffer.frames();
    let per_column = (frames as f64 / columns as f64).ceil().max(1.0) as usize;
    let mut out = Vec::with_capacity(columns);
    for column in 0..columns {
        let start = column * per_column;
        let end = (start + per_column).min(frames);
        if start >= end {
            out.push(WaveformColumn { min: 0.0, max: 0.0, rms: 0.0 });
            continue;
        }
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        let mut sum_sq = 0.0f64;
        for frame in start..end {
            let mut sample = 0.0f32;
            for channel in &buffer.channels {
                sample += channel[frame];
            }
            sample /= buffer.channel_count() as f32;
            min = min.min(sample);
            max = max.max(sample);
            sum_sq += sample as f64 * sample as f64;
        }
        out.push(WaveformColumn { min, max, rms: (sum_sq / (end - start) as f64).sqrt() as f32 });
    }
    let seconds_per_column = per_column as f64 / buffer.sample_rate as f64;
    Waveform { columns: out, sample_rate: buffer.sample_rate, seconds_per_column }
}

/// Peak amplitude (0..1) of a column for meter/colour mapping.
pub fn column_amplitude(column: &WaveformColumn) -> f32 {
    column.min.abs().max(column.max.abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_min_max_and_energy() {
        let sr = 1000;
        let mut samples = vec![0.0f32; 1000];
        for (i, s) in samples.iter_mut().enumerate() {
            *s = (i as f32 * 0.05).sin() * 0.8;
        }
        let buffer = AudioBuffer::mono(samples, sr);
        let wave = compute_peaks(&buffer, 10);
        assert_eq!(wave.columns.len(), 10);
        assert!((wave.seconds_per_column - 0.1).abs() < 1e-9);
        for column in &wave.columns {
            assert!(column.max > 0.5, "column max {}", column.max);
            assert!(column.min < -0.5);
            assert!(column.rms > 0.3 && column.rms < 0.8);
        }
        assert!((wave.duration() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn silent_and_short_inputs() {
        let silence = AudioBuffer::mono(vec![0.0; 4000], 1000);
        let wave = compute_peaks(&silence, 8);
        assert!(wave.columns.iter().all(|c| c.min == 0.0 && c.max == 0.0 && c.rms == 0.0));

        let tiny = AudioBuffer::mono(vec![0.4, -0.4], 1000);
        let wave = compute_peaks(&tiny, 4);
        assert_eq!(wave.columns.len(), 4);
        assert_eq!(column_amplitude(&wave.columns[0]), 0.4);
        assert_eq!(wave.columns[3], WaveformColumn { min: 0.0, max: 0.0, rms: 0.0 });
    }

    #[test]
    fn stereo_is_downmixed() {
        let left = vec![0.6; 100];
        let right = vec![-0.6; 100];
        let buffer = AudioBuffer::new(1000, vec![left, right]);
        let wave = compute_peaks(&buffer, 1);
        // perfect cancellation -> near-zero column
        assert!(column_amplitude(&wave.columns[0]).abs() < 1e-6);
    }
}

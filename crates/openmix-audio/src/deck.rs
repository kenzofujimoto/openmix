//! One deck: stem/full-mix channels -> per-channel gains -> 3-band EQ ->
//! fader/mute -> crossfader gain, summed into the engine's master bus.
//!
//! Positions are source-timeline seconds; the beat grid is `@openmix/core`'s
//! `anchor + n * 60/bpm`. The pitch fader drives `rate`; with key-lock on the
//! audio goes through WSOLA (tempo follows, pitch does not), with it off the
//! reader resamples linearly (vinyl: pitch follows tempo).

use std::collections::HashMap;

use openmix_core::beatgrid::{beat_period_sec, beat_position_at, create_beat_grid, BeatGrid};
use openmix_core::sync::DeckPhaseState;
use openmix_core::types::StemName;

use crate::biquad::{biquad_coeffs, BiquadCoeffs, BiquadState, FilterKind};
use crate::buffer::AudioBuffer;
use crate::dsp::{clamp, db_to_gain, eq_knob_to_db, EQ_HIGH_HZ, EQ_LOW_HZ, EQ_MID_HZ, EQ_MID_Q, PITCH_MAX_PERCENT};
use crate::stretch::Wsola;

pub const HOT_CUE_SLOTS: usize = 8;
pub const LOOP_BEATS_OPTIONS: [u32; 5] = [1, 2, 4, 8, 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationMode {
    Off,
    Vocals,
    Instrumental,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqBand {
    Low,
    Mid,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopState {
    pub start_sec: f64,
    pub end_sec: f64,
    pub beats: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotCueAction {
    Armed,
    RecallPause,
    CuePlay,
}

#[derive(Debug, Clone, Default)]
pub struct DeckLoaded {
    pub track_id: String,
    pub full_mix: Option<AudioBuffer>,
    pub stems: HashMap<StemName, AudioBuffer>,
    pub grid: Option<BeatGrid>,
}

struct Channel {
    /// None = the full-mix path (used when the deck has no stems).
    name: Option<StemName>,
    buffer: AudioBuffer,
    gain_db: f32,
    mute: bool,
    /// Click-free ramp toward the computed target, updated per block.
    current_gain: f64,
    ws: [Wsola; 2],
    /// Absolute buffer frame index of the next sample pushed to `ws`.
    pushed_upto: i64,
}

fn make_channel(name: Option<StemName>, buffer: AudioBuffer) -> Channel {
    Channel {
        name,
        buffer,
        gain_db: 0.0,
        mute: false,
        current_gain: 1.0,
        ws: [Wsola::default(), Wsola::default()],
        pushed_upto: 0,
    }
}

pub struct Deck {
    pub id: String,
    sample_rate: u32,
    track_id: String,
    has_stems: bool,
    /// Stem order follows STEM_NAMES; one unnamed channel when no stems exist.
    channels: Vec<Channel>,
    soloed: Vec<StemName>,
    isolation: IsolationMode,
    grid: Option<BeatGrid>,
    hot_cues: Vec<Option<f64>>,
    loop_region: Option<LoopState>,
    playing: bool,
    position: f64,
    pitch_percent: f64,
    keylock: bool,
    volume_db: f32,
    muted: bool,
    eq_knobs: [f32; 3],
    eq_coeffs: [BiquadCoeffs; 3],
    eq_state: [[BiquadState; 2]; 3],
    xfade_gain: f64,
    last_peak: f32,
    max_pitch: f64,
}

impl Deck {
    pub fn new(id: impl Into<String>, sample_rate: u32) -> Self {
        let eq_coeffs = default_eq_coeffs(sample_rate as f64);
        Self {
            id: id.into(),
            sample_rate,
            track_id: String::new(),
            has_stems: false,
            channels: Vec::new(),
            soloed: Vec::new(),
            isolation: IsolationMode::Off,
            grid: None,
            hot_cues: vec![None; HOT_CUE_SLOTS],
            loop_region: None,
            playing: false,
            position: 0.0,
            pitch_percent: 0.0,
            keylock: true,
            volume_db: 0.0,
            muted: false,
            eq_knobs: [0.0; 3],
            eq_coeffs,
            eq_state: [[BiquadState::default(); 2]; 3],
            xfade_gain: 1.0,
            last_peak: 0.0,
            max_pitch: PITCH_MAX_PERCENT,
        }
    }

    pub fn with_max_pitch(mut self, percent: f64) -> Self {
        self.max_pitch = percent;
        self
    }

    // --- identity & loading ------------------------------------------------------

    pub fn track_id(&self) -> &str {
        &self.track_id
    }

    pub fn has_stem_path(&self) -> bool {
        self.has_stems
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn duration(&self) -> f64 {
        self.channels.iter().map(|channel| channel.buffer.duration()).fold(0.0, f64::max)
    }

    pub fn grid(&self) -> Option<&BeatGrid> {
        self.grid.as_ref()
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Load a track: stops transport and resets cues/loops (the app layer
    /// restores saved cues from the library afterwards).
    pub fn load(&mut self, track: DeckLoaded) -> Result<(), String> {
        let mut stems: Vec<(StemName, AudioBuffer)> = track
            .stems
            .into_iter()
            .filter(|(_, buffer)| buffer.sample_rate == self.sample_rate)
            .collect();
        stems.sort_by_key(|(name, _)| stem_order(*name));
        if stems.is_empty() && track.full_mix.is_none() {
            return Err("deck needs a full mix or at least one stem".to_string());
        }
        let grid = match &track.grid {
            Some(grid) => Some(create_beat_grid(grid).map_err(|error| error.to_string())?),
            None => None,
        };
        if let Some(full) = &track.full_mix {
            if full.sample_rate != self.sample_rate {
                return Err(format!("buffer sampleRate {} != context {}", full.sample_rate, self.sample_rate));
            }
        }
        self.has_stems = !stems.is_empty();
        self.channels = if self.has_stems {
            stems.into_iter().map(|(name, buffer)| make_channel(Some(name), buffer)).collect()
        } else {
            vec![make_channel(None, track.full_mix.expect("checked above"))]
        };
        self.track_id = track.track_id;
        self.grid = grid;
        self.playing = false;
        self.position = 0.0;
        self.pitch_percent = 0.0;
        self.hot_cues = vec![None; HOT_CUE_SLOTS];
        self.loop_region = None;
        self.soloed.clear();
        self.isolation = IsolationMode::Off;
        for channel in self.channels.iter_mut() {
            channel.gain_db = 0.0;
            channel.mute = false;
            channel.current_gain = 1.0;
        }
        for state in self.eq_state.iter_mut() {
            for side in state.iter_mut() {
                side.reset();
            }
        }
        Ok(())
    }

    /// Attach separated stems to a deck playing its full mix (anticipatory
    /// path). Sources swap at the exact current position.
    pub fn attach_stems(&mut self, stems: HashMap<StemName, AudioBuffer>) -> Result<(), String> {
        let mut incoming: Vec<(StemName, AudioBuffer)> = stems.into_iter().collect();
        incoming.sort_by_key(|(name, _)| stem_order(*name));
        if incoming.is_empty() {
            return Err("attach_stems needs at least one stem buffer".to_string());
        }
        for (_, buffer) in &incoming {
            if buffer.sample_rate != self.sample_rate {
                return Err(format!("stem sampleRate {} != context {}", buffer.sample_rate, self.sample_rate));
            }
        }
        let was_playing = self.playing;
        let at = self.position;
        self.playing = false;
        let mut channels: Vec<Channel> = Vec::new();
        for (name, buffer) in incoming {
            let previous_gain = self.channels.iter().find(|c| c.name == Some(name)).map(|c| c.current_gain);
            let mut channel = make_channel(Some(name), buffer);
            if let Some(gain) = previous_gain {
                channel.current_gain = gain;
            }
            channels.push(channel);
        }
        // keep previously attached stems that were not replaced
        for name in [
            StemName::Vocals,
            StemName::Drums,
            StemName::Bass,
            StemName::Other,
        ] {
            if channels.iter().any(|channel| channel.name == Some(name)) {
                continue;
            }
            if let Some(existing) = self.channels.iter().find(|channel| channel.name == Some(name)) {
                let mut keep = make_channel(Some(name), existing.buffer.clone());
                keep.current_gain = existing.current_gain;
                channels.push(keep);
            }
        }
        self.channels = channels;
        self.has_stems = true;
        if was_playing {
            self.play(Some(at));
        }
        Ok(())
    }

    // --- transport -------------------------------------------------------------

    pub fn play(&mut self, from: Option<f64>) {
        let start = clamp(from.unwrap_or(self.position), 0.0, self.duration());
        self.position = start;
        self.playing = true;
        self.reset_streams(start);
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    pub fn toggle_play(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play(None);
        }
    }

    pub fn stop(&mut self) {
        self.playing = false;
        self.position = 0.0;
    }

    pub fn seek(&mut self, seconds: f64) {
        let at = clamp(if seconds.is_finite() { seconds } else { 0.0 }, 0.0, self.duration());
        self.position = at;
        self.reset_streams(at);
    }

    fn reset_streams(&mut self, at_sec: f64) {
        let frame = (at_sec * self.sample_rate as f64) as i64;
        for channel in self.channels.iter_mut() {
            reset_stream(channel, frame);
        }
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn effective_bpm(&self) -> Option<f64> {
        self.grid.as_ref().map(|grid| grid.bpm * self.rate())
    }

    /// State for `compute_phase_offset` (source timeline).
    pub fn beat_state(&self) -> Option<DeckPhaseState> {
        let grid = self.grid.as_ref()?;
        Some(DeckPhaseState {
            anchor_sec: grid.anchor_sec,
            bpm: grid.bpm,
            position_sec: self.position,
            beats_per_bar: Some(grid.beats_per_bar),
        })
    }

    pub fn nudge_position(&mut self, delta_sec: f64) {
        self.seek(self.position + delta_sec);
    }

    // --- pitch & key-lock ---------------------------------------------------------

    pub fn pitch_percent(&self) -> f64 {
        self.pitch_percent
    }

    pub fn rate(&self) -> f64 {
        1.0 + self.pitch_percent / 100.0
    }

    pub fn keylock(&self) -> bool {
        self.keylock
    }

    pub fn max_pitch(&self) -> f64 {
        self.max_pitch
    }

    /// Set the pitch fader in percent, clamped to +/- max_pitch.
    pub fn set_pitch_percent(&mut self, percent: f64) -> f64 {
        let next = clamp(if percent.is_finite() { percent } else { 0.0 }, -self.max_pitch, self.max_pitch);
        self.pitch_percent = next;
        next
    }

    /// true = key-lock on (pitch preserved while tempo changes).
    pub fn set_keylock(&mut self, on: bool) {
        self.keylock = on;
    }

    // --- channel strip -------------------------------------------------------------

    pub fn set_volume_db(&mut self, db: f32) {
        self.volume_db = if db.is_finite() { db } else { 0.0 };
    }

    pub fn volume_db(&self) -> f32 {
        self.volume_db
    }

    pub fn set_muted(&mut self, mute: bool) {
        self.muted = mute;
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Engine hook: the crossfader curve value for this deck's slot.
    pub fn set_crossfader_gain(&mut self, gain: f64) {
        self.xfade_gain = clamp(gain, 0.0, 2.0);
    }

    pub fn set_eq_knob(&mut self, band: EqBand, knob: f32) {
        self.eq_knobs[band_index(band)] = knob.clamp(-1.0, 1.0);
        self.refresh_eq();
    }

    pub fn eq_knob(&self, band: EqBand) -> f32 {
        self.eq_knobs[band_index(band)]
    }

    fn refresh_eq(&mut self) {
        let sr = self.sample_rate as f64;
        if let Ok(coeffs) =
            biquad_coeffs(FilterKind::LowShelf, EQ_LOW_HZ as f64, sr, eq_knob_to_db(self.eq_knobs[0]) as f64, 0.707)
        {
            self.eq_coeffs[0] = coeffs;
        }
        if let Ok(coeffs) =
            biquad_coeffs(FilterKind::Peaking, EQ_MID_HZ as f64, sr, eq_knob_to_db(self.eq_knobs[1]) as f64, EQ_MID_Q as f64)
        {
            self.eq_coeffs[1] = coeffs;
        }
        if let Ok(coeffs) =
            biquad_coeffs(FilterKind::HighShelf, EQ_HIGH_HZ as f64, sr, eq_knob_to_db(self.eq_knobs[2]) as f64, 0.707)
        {
            self.eq_coeffs[2] = coeffs;
        }
    }

    pub fn set_stem_gain(&mut self, stem: StemName, gain_db: f32) -> Result<(), String> {
        self.require_stems()?;
        if let Some(channel) = self.channel_mut(stem) {
            channel.gain_db = if gain_db.is_finite() { gain_db } else { 0.0 };
        }
        Ok(())
    }

    pub fn stem_gain_db(&self, stem: StemName) -> f32 {
        self.channel(stem).map(|channel| channel.gain_db).unwrap_or(0.0)
    }

    pub fn set_stem_mute(&mut self, stem: StemName, mute: bool) -> Result<(), String> {
        self.require_stems()?;
        if let Some(channel) = self.channel_mut(stem) {
            channel.mute = mute;
        }
        Ok(())
    }

    pub fn is_stem_muted(&self, stem: StemName) -> bool {
        self.channel(stem).is_some_and(|channel| channel.mute)
    }

    /// Toggle per-stem solo. Solo is deck-local; any soloed stem silences the rest.
    pub fn toggle_stem_solo(&mut self, stem: StemName) -> Result<bool, String> {
        self.require_stems()?;
        if !self.has(stem) {
            return Err(format!("stem {stem} not loaded on deck {}", self.id));
        }
        if let Some(at) = self.soloed.iter().position(|solo| *solo == stem) {
            self.soloed.remove(at);
            Ok(false)
        } else {
            self.soloed.push(stem);
            Ok(true)
        }
    }

    pub fn clear_stem_solos(&mut self) {
        self.soloed.clear();
    }

    pub fn soloed_stems(&self) -> &[StemName] {
        &self.soloed
    }

    pub fn loaded_stems(&self) -> Vec<StemName> {
        self.channels.iter().filter_map(|channel| channel.name).collect()
    }

    /// Core feature: instant acapella / instrumental via gain ramps only —
    /// no seek, so it toggles within one render quantum.
    pub fn set_isolation(&mut self, mode: IsolationMode) -> Result<(), String> {
        self.require_stems()?;
        self.isolation = mode;
        Ok(())
    }

    pub fn isolation_mode(&self) -> IsolationMode {
        self.isolation
    }

    /// Linear gain a stem channel ramps toward right now.
    pub fn stem_output_gain(&self, stem: StemName) -> f64 {
        if !self.has_stems {
            return 0.0;
        }
        let Some(channel) = self.channel(stem) else { return 0.0 };
        if channel.mute {
            return 0.0;
        }
        if !self.soloed.is_empty() && !self.soloed.contains(&stem) {
            return 0.0;
        }
        match self.isolation {
            IsolationMode::Vocals if stem != StemName::Vocals => 0.0,
            IsolationMode::Instrumental if stem == StemName::Vocals => 0.0,
            _ => db_to_gain(channel.gain_db) as f64,
        }
    }

    fn channel(&self, stem: StemName) -> Option<&Channel> {
        self.channels.iter().find(|channel| channel.name == Some(stem))
    }

    fn channel_mut(&mut self, stem: StemName) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|channel| channel.name == Some(stem))
    }

    fn has(&self, stem: StemName) -> bool {
        self.channel(stem).is_some()
    }

    fn check_slot(&self, slot: usize) -> Result<(), String> {
        if slot >= HOT_CUE_SLOTS {
            return Err(format!("hot cue slot must be an integer in [0, {}], got {slot}", HOT_CUE_SLOTS - 1));
        }
        Ok(())
    }

    fn require_stems(&self) -> Result<(), String> {
        if self.has_stems {
            Ok(())
        } else {
            Err(format!("deck {} has no stems loaded", self.id))
        }
    }

    // --- hot cues -------------------------------------------------------------

    pub fn hot_cues(&self) -> &[Option<f64>] {
        &self.hot_cues
    }

    pub fn hot_cue(&self, slot: usize) -> Option<f64> {
        self.hot_cues.get(slot).copied().flatten()
    }

    /// Place (or overwrite) a hot cue; snaps to the grid when one exists.
    pub fn set_hot_cue(&mut self, slot: usize, at: Option<f64>, quantize: bool) -> Result<Option<f64>, String> {
        self.check_slot(slot)?;
        let raw = at.unwrap_or(self.position);
        if !raw.is_finite() || raw < 0.0 || raw > self.duration() {
            return Ok(None);
        }
        let placed = match (&self.grid, quantize) {
            (Some(grid), true) => {
                let period = beat_period_sec(grid.bpm).map_err(|error| error.to_string())?;
                (grid.anchor_sec + ((raw - grid.anchor_sec) / period).round() * period).max(0.0)
            }
            _ => raw,
        };
        self.hot_cues[slot] = Some(placed);
        Ok(Some(placed))
    }

    pub fn clear_hot_cue(&mut self, slot: usize) -> Result<(), String> {
        self.check_slot(slot)?;
        self.hot_cues[slot] = None;
        Ok(())
    }

    /// CDJ pad behaviour: playing -> jump to the cue and pause; paused -> play
    /// from the cue. An empty slot arms the cue at the current position.
    pub fn trigger_hot_cue(&mut self, slot: usize) -> Result<HotCueAction, String> {
        self.check_slot(slot)?;
        match self.hot_cues[slot] {
            None => {
                self.set_hot_cue(slot, None, self.grid.is_some())?;
                Ok(HotCueAction::Armed)
            }
            Some(cue) => {
                if self.playing {
                    self.pause();
                    self.seek(cue);
                    Ok(HotCueAction::RecallPause)
                } else {
                    self.play(Some(cue));
                    Ok(HotCueAction::CuePlay)
                }
            }
        }
    }

    // --- loops -------------------------------------------------------------------

    pub fn loop_state(&self) -> Option<LoopState> {
        self.loop_region
    }

    /// Capture a loop of `beats` grid beats starting at the next beat line.
    pub fn set_loop_beats(&mut self, beats: u32) -> Result<LoopState, String> {
        if beats == 0 {
            return Err(format!("loop beats must be a positive integer, got {beats}"));
        }
        let grid = self.grid.clone().ok_or_else(|| "loop requires a beat grid".to_string())?;
        let period = beat_period_sec(grid.bpm).map_err(|error| error.to_string())?;
        let start_raw = self.position;
        let idx = ((start_raw - grid.anchor_sec) / period - 1e-9).ceil();
        let start = (grid.anchor_sec + idx * period).max(0.0);
        let end = (start + beats as f64 * period).min(self.duration().max(start + 0.001));
        if end <= start {
            return Err("loop region is past the end of the track".to_string());
        }
        let state = LoopState { start_sec: start, end_sec: end, beats };
        self.loop_region = Some(state);
        Ok(state)
    }

    /// Loop roll: restart the region from its beginning without changing it.
    pub fn retrigger_loop(&mut self) {
        if let Some(state) = self.loop_region {
            self.seek(state.start_sec);
        }
    }

    /// Exit the loop. `resume_from_grid = true` continues at the loop end
    /// position (Rekordbox behaviour).
    pub fn exit_loop(&mut self, resume_from_grid: bool) {
        let Some(state) = self.loop_region.take() else { return };
        if resume_from_grid {
            self.seek(clamp(state.end_sec, 0.0, self.duration()));
        }
    }

    // --- beat grid ------------------------------------------------------------------

    /// Editable grid: replacing it keeps the musical position (same beat
    /// index), so a corrected grid does not move the playhead out of the bar.
    pub fn set_grid(&mut self, grid: Option<BeatGrid>) -> Result<(), String> {
        let next = match &grid {
            Some(grid) => Some(create_beat_grid(grid).map_err(|error| error.to_string())?),
            None => None,
        };
        let old = self.grid.clone();
        let pos = self.position;
        let mut mapped = pos;
        let mut loop_replacement = self.loop_region;
        if let (Some(old), Some(new)) = (&old, &next) {
            if let (Ok(beats), Ok(period)) = (beat_position_at(old, pos), beat_period_sec(new.bpm)) {
                mapped = (new.anchor_sec + beats * period).max(0.0);
            }
            if let Some(current) = self.loop_region {
                if let (Ok(start_beats), Ok(period)) =
                    (beat_position_at(old, current.start_sec), beat_period_sec(new.bpm))
                {
                    let start_index = start_beats.round();
                    loop_replacement = Some(LoopState {
                        start_sec: (new.anchor_sec + start_index * period).max(0.0),
                        end_sec: (new.anchor_sec + (start_index + current.beats as f64) * period).max(0.0),
                        beats: current.beats,
                    });
                }
            }
        }
        self.grid = next;
        self.loop_region = loop_replacement.filter(|region| region.end_sec > region.start_sec);
        self.seek(mapped);
        Ok(())
    }

    /// Snap the playhead to the nearest grid line.
    pub fn snap_to_beat(&mut self) {
        let Some(grid) = self.grid.clone() else { return };
        if let Ok(period) = beat_period_sec(grid.bpm) {
            let beats = ((self.position - grid.anchor_sec) / period).round();
            let snapped = (grid.anchor_sec + beats * period).max(0.0);
            self.seek(snapped);
        }
    }

    pub fn last_peak(&self) -> f32 {
        self.last_peak
    }

    // --- rendering (audio thread) ---------------------------------------------------

    /// Add this deck's contribution into `mix_l/mix_r`, and when `monitor` is
    /// supplied also the pre-fader post-EQ monitor tap.
    pub fn render(
        &mut self,
        mix_l: &mut [f32],
        mix_r: &mut [f32],
        monitor: Option<(&mut [f32], &mut [f32])>,
        frames: usize,
    ) {
        if !self.playing || frames == 0 {
            self.last_peak = 0.0;
            return;
        }
        let rate = self.rate();
        let sr = self.sample_rate;
        let span_sec = frames as f64 / sr as f64 * rate;
        let block_start = self.position;
        let block_end = block_start + span_sec;
        let wrap = self.loop_region.filter(|region| block_end >= region.end_sec && block_start < region.end_sec);
        let n1 = match &wrap {
            Some(region) => {
                (((region.end_sec - block_start) / rate * sr as f64).ceil() as usize).min(frames)
            }
            None => frames,
        };

        let targets: Vec<f64> = self
            .channels
            .iter()
            .map(|channel| match channel.name {
                Some(stem) if self.has_stems => self.stem_output_gain(stem),
                None if !self.has_stems => 1.0,
                _ => 0.0,
            })
            .collect();

        let mut deck_l = vec![0.0f32; frames];
        let mut deck_r = vec![0.0f32; frames];
        for (index, channel) in self.channels.iter_mut().enumerate() {
            let target = targets[index];
            let from = channel.current_gain;
            let keylock = self.keylock && (rate - 1.0).abs() > 1e-4;
            if from.abs() < 1e-9 && target.abs() < 1e-9 {
                // fully silent: keep WSOLA pointers advancing so unmute stays in phase
                if keylock {
                    advance_silent(channel, block_start, frames, rate, sr);
                }
                channel.current_gain = target;
                continue;
            }
            let (l, r) = read_channel(channel, block_start, n1, rate, keylock, sr);
            for i in 0..n1 {
                let gain = (from + (target - from) * (i as f64 / n1.max(1) as f64)) as f32;
                deck_l[i] += l[i] * gain;
                deck_r[i] += r[i] * gain;
            }
            if let Some(region) = &wrap {
                let n2 = frames - n1;
                if n2 > 0 {
                    reset_stream(channel, (region.start_sec * sr as f64) as i64);
                    let (l2, r2) = read_channel(channel, region.start_sec, n2, rate, keylock, sr);
                    for i in 0..n2 {
                        deck_l[n1 + i] += l2[i] * target as f32;
                        deck_r[n1 + i] += r2[i] * target as f32;
                    }
                }
            }
            channel.current_gain = target;
        }

        // 3-band EQ over the summed deck signal.
        for band in 0..3 {
            let coeffs = self.eq_coeffs[band];
            for (side, block) in [(0usize, deck_l.as_mut_slice()), (1, deck_r.as_mut_slice())] {
                for sample in block.iter_mut().take(frames) {
                    *sample = self.eq_state[band][side].process(&coeffs, *sample as f64) as f32;
                }
            }
        }

        let out_gain = (if self.muted { 0.0 } else { db_to_gain(self.volume_db) }) as f64 * self.xfade_gain;
        let mut peak = 0.0f32;
        for i in 0..frames {
            let l = (deck_l[i] as f64 * out_gain) as f32;
            let r = (deck_r[i] as f64 * out_gain) as f32;
            mix_l[i] += l;
            mix_r[i] += r;
            peak = peak.max(l.abs()).max(r.abs());
        }
        if let Some((m_l, m_r)) = monitor {
            for i in 0..frames {
                m_l[i] += deck_l[i];
                m_r[i] += deck_r[i];
            }
        }
        self.last_peak = peak;

        // transport advance / loop wrap / end-of-track
        if let Some(region) = &wrap {
            self.position = region.start_sec + (block_end - region.end_sec);
        } else if block_end >= self.duration() {
            self.position = self.duration();
            self.playing = false;
        } else {
            self.position = block_end;
        }
    }
}

fn band_index(band: EqBand) -> usize {
    match band {
        EqBand::Low => 0,
        EqBand::Mid => 1,
        EqBand::High => 2,
    }
}

fn stem_order(stem: StemName) -> usize {
    use openmix_core::types::STEM_NAMES;
    STEM_NAMES.iter().position(|name| *name == stem).unwrap_or(usize::MAX)
}

pub fn default_eq_coeffs(sample_rate: f64) -> [BiquadCoeffs; 3] {
    [
        biquad_coeffs(FilterKind::LowShelf, EQ_LOW_HZ as f64, sample_rate, 0.0, 0.707).expect("low shelf"),
        biquad_coeffs(FilterKind::Peaking, EQ_MID_HZ as f64, sample_rate, 0.0, EQ_MID_Q as f64).expect("peaking"),
        biquad_coeffs(FilterKind::HighShelf, EQ_HIGH_HZ as f64, sample_rate, 0.0, 0.707).expect("high shelf"),
    ]
}

fn reset_stream(channel: &mut Channel, frame: i64) {
    channel.ws[0].reset();
    channel.ws[1].reset();
    channel.pushed_upto = frame;
}

/// Produce `n` output frames of one channel starting at `start_sec`.
fn read_channel(
    channel: &mut Channel,
    start_sec: f64,
    n: usize,
    rate: f64,
    keylock: bool,
    sample_rate: u32,
) -> (Vec<f32>, Vec<f32>) {
    if !keylock {
        let base = start_sec * sample_rate as f64;
        let mut l = Vec::with_capacity(n);
        let mut r = Vec::with_capacity(n);
        for i in 0..n {
            let pos = base + i as f64 * rate;
            let left = channel.buffer.read_frame(0, pos);
            let right = if channel.buffer.channel_count() > 1 {
                channel.buffer.read_frame(1, pos)
            } else {
                left
            };
            l.push(left);
            r.push(right);
        }
        return (l, r);
    }
    feed_wsola(channel, start_sec, n, rate, sample_rate);
    let l = channel.ws[0].process(n, rate);
    let r = channel.ws[1].process(n, rate);
    (l, r)
}

/// Push the lookahead window the WSOLA needs for the next `n` output frames.
fn feed_wsola(channel: &mut Channel, start_sec: f64, n: usize, rate: f64, sample_rate: u32) {
    let total = channel.buffer.frames() as i64;
    let start_frame = (start_sec * sample_rate as f64) as i64;
    if channel.pushed_upto < start_frame {
        channel.pushed_upto = start_frame;
    }
    let needed = (start_frame + (n as f64 * rate).ceil() as i64 + channel.ws[0].lookahead() as i64).min(total);
    while channel.pushed_upto < needed {
        let from = channel.pushed_upto as usize;
        let to = (from + 4096).min(needed as usize);
        if to <= from {
            break;
        }
        let slice_l: Vec<f32> = (from..to).map(|frame| channel.buffer.read_frame(0, frame as f64)).collect();
        let slice_r: Vec<f32> = if channel.buffer.channel_count() > 1 {
            (from..to).map(|frame| channel.buffer.read_frame(1, frame as f64)).collect()
        } else {
            slice_l.clone()
        };
        channel.ws[0].push(&slice_l);
        channel.ws[1].push(&slice_r);
        channel.pushed_upto = to as i64;
    }
}

/// Silent stem: consume its timeline without producing audible samples.
fn advance_silent(channel: &mut Channel, start_sec: f64, frames: usize, rate: f64, sample_rate: u32) {
    feed_wsola(channel, start_sec, frames, rate, sample_rate);
    channel.ws[0].process(frames, rate);
    channel.ws[1].process(frames, rate);
}

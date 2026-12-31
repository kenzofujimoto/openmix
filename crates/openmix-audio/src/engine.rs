//! The mixer: N decks -> crossfader gains -> master sum -> soft limiter ->
//! tanh soft-clip -> master gain. `process_block` is the single audio entry
//! point; the cpal callback (player.rs) and the unit tests call the same code.

use openmix_core::sync::{compute_phase_offset, compute_tempo_sync};
use openmix_core::types::BeatQuantize;

use crate::deck::Deck;
use crate::dsp::{
    crossfader_gains, db_to_gain, peak, soft_clip, soft_clip_curve, CrossfaderCurve,
    DEFAULT_LIMITER, LimiterSettings,
};

pub const DEFAULT_DECKS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncReport {
    pub pitch_percent: f64,
    pub target_rate: f64,
    pub clamped: bool,
    pub offset_beats: f64,
    pub offset_sec: f64,
}

pub struct AudioEngine {
    sample_rate: u32,
    decks: Vec<Deck>,
    crossfader: f64,
    curve: CrossfaderCurve,
    limiter: LimiterSettings,
    limiter_gr_db: f32,
    soft_clip_curve: Vec<f32>,
    master_gain_db: f32,
    monitor_deck: Option<String>,
    master_peak: f32,
    monitor_peak: f32,
    mix_l: Vec<f32>,
    mix_r: Vec<f32>,
    mon_l: Vec<f32>,
    mon_r: Vec<f32>,
    last_monitor: Option<(Vec<f32>, Vec<f32>)>,
    deck_counter: usize,
}

impl AudioEngine {
    pub fn new(sample_rate: u32) -> Self {
        Self::with_decks(sample_rate, DEFAULT_DECKS)
    }

    pub fn with_decks(sample_rate: u32, decks: usize) -> Self {
        let mut engine = Self {
            sample_rate,
            decks: Vec::new(),
            crossfader: 0.5,
            curve: CrossfaderCurve::ConstantPower,
            limiter: DEFAULT_LIMITER,
            limiter_gr_db: 0.0,
            soft_clip_curve: soft_clip_curve(2049, 0.8),
            master_gain_db: 0.0,
            monitor_deck: None,
            master_peak: 0.0,
            monitor_peak: 0.0,
            mix_l: Vec::new(),
            mix_r: Vec::new(),
            mon_l: Vec::new(),
            mon_r: Vec::new(),
            last_monitor: None,
            deck_counter: 0,
        };
        for _ in 0..decks {
            engine.add_deck();
        }
        engine
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Create a deck; ids are `deck-1`, `deck-2`, ... in creation order.
    pub fn add_deck(&mut self) -> String {
        self.deck_counter += 1;
        let id = format!("deck-{}", self.deck_counter);
        self.decks.push(Deck::new(id.clone(), self.sample_rate));
        self.apply_crossfader();
        id
    }

    pub fn decks(&self) -> &[Deck] {
        &self.decks
    }

    pub fn deck(&self, id: &str) -> Option<&Deck> {
        self.decks.iter().find(|deck| deck.id == id)
    }

    pub fn deck_mut(&mut self, id: &str) -> Option<&mut Deck> {
        self.decks.iter_mut().find(|deck| deck.id == id)
    }

    pub fn remove_deck(&mut self, id: &str) -> bool {
        let before = self.decks.len();
        self.decks.retain(|deck| deck.id != id);
        if self.monitor_deck.as_deref() == Some(id) {
            self.monitor_deck = None;
        }
        self.apply_crossfader();
        self.decks.len() != before
    }

    // --- mixer controls ---------------------------------------------------------

    /// Crossfader position in [0, 1]: 0 = first deck only, 1 = second deck.
    /// Third and later decks always pass at unity (2 x 2 hardware layout).
    pub fn set_crossfader(&mut self, x: f64) {
        self.crossfader = x.clamp(0.0, 1.0);
        self.apply_crossfader();
    }

    pub fn crossfader(&self) -> f64 {
        self.crossfader
    }

    pub fn set_crossfader_curve(&mut self, curve: CrossfaderCurve) {
        self.curve = curve;
        self.apply_crossfader();
    }

    fn apply_crossfader(&mut self) {
        let (a, b) = crossfader_gains(self.crossfader, self.curve);
        for (index, deck) in self.decks.iter_mut().enumerate() {
            let gain = match index {
                0 => a,
                1 => b,
                _ => 1.0,
            };
            deck.set_crossfader_gain(gain);
        }
    }

    pub fn set_master_gain_db(&mut self, db: f32) {
        self.master_gain_db = db;
    }

    pub fn master_gain_db(&self) -> f32 {
        self.master_gain_db
    }

    pub fn set_limiter(&mut self, settings: LimiterSettings) -> Result<(), String> {
        self.limiter = settings.validate()?;
        Ok(())
    }

    pub fn limiter(&self) -> LimiterSettings {
        self.limiter
    }

    /// Headphone cue select: which deck's pre-fader signal feeds the monitor
    /// bus (`None` mutes monitoring).
    pub fn set_monitor_deck(&mut self, deck_id: Option<String>) {
        self.monitor_deck = deck_id;
    }

    pub fn monitor_deck(&self) -> Option<&str> {
        self.monitor_deck.as_deref()
    }

    pub fn master_peak(&self) -> f32 {
        self.master_peak
    }

    pub fn monitor_peak(&self) -> f32 {
        self.monitor_peak
    }

    /// Gain reduction applied by the limiter, positive dB (0 = idle).
    pub fn limiter_reduction_db(&self) -> f32 {
        -self.limiter_gr_db
    }

    // --- transport helpers ---------------------------------------------------------

    /// Beat-sync the follower to the leader: tempo first (`compute_tempo_sync`),
    /// then phase (`compute_phase_offset`) by nudging the follower position.
    pub fn sync_deck(&mut self, follower_id: &str, leader_id: &str, quantize: BeatQuantize) -> Result<SyncReport, String> {
        let (leader_index, follower_index) = {
            let leader = self
                .decks
                .iter()
                .position(|deck| deck.id == leader_id)
                .ok_or_else(|| format!("unknown leader deck {leader_id}"))?;
            let follower = self
                .decks
                .iter()
                .position(|deck| deck.id == follower_id)
                .ok_or_else(|| format!("unknown follower deck {follower_id}"))?;
            (leader, follower)
        };
        if leader_index == follower_index {
            return Err("cannot sync a deck to itself".to_string());
        }
        let leader_bpm = self
            .decks
            .get(leader_index)
            .and_then(Deck::effective_bpm)
            .ok_or_else(|| format!("leader deck {leader_id} has no beat grid"))?;
        let follower_bpm = self
            .decks
            .get(follower_index)
            .and_then(|deck| deck.grid().map(|grid| grid.bpm))
            .ok_or_else(|| format!("follower deck {follower_id} has no beat grid"))?;
        let max_pitch = self.decks[follower_index].max_pitch();
        let tempo = compute_tempo_sync(leader_bpm, follower_bpm, max_pitch).map_err(|error| error.to_string())?;
        self.decks[follower_index].set_pitch_percent(tempo.pitch_percent);
        let leader_state = self.decks[leader_index]
            .beat_state()
            .ok_or_else(|| "leader beat state unavailable".to_string())?;
        let follower_state = self.decks[follower_index]
            .beat_state()
            .ok_or_else(|| "follower beat state unavailable".to_string())?;
        let phase = compute_phase_offset(&leader_state, &follower_state, quantize).map_err(|error| error.to_string())?;
        self.decks[follower_index].nudge_position(phase.offset_sec);
        Ok(SyncReport {
            pitch_percent: tempo.pitch_percent,
            target_rate: tempo.target_rate,
            clamped: tempo.clamped,
            offset_beats: phase.offset_beats,
            offset_sec: phase.offset_sec,
        })
    }

    // --- rendering -------------------------------------------------------------

    /// Render one block. `out` is interleaved stereo (2 * frames floats).
    /// When a monitor deck is selected its pre-fader signal lands in
    /// `last_monitor` (read via [AudioEngine::monitor_block]).
    pub fn process_block(&mut self, out: &mut [f32], frames: usize) {
        self.mix_l.resize(frames, 0.0);
        self.mix_r.resize(frames, 0.0);
        self.mix_l.iter_mut().take(frames).for_each(|s| *s = 0.0);
        self.mix_r.iter_mut().take(frames).for_each(|s| *s = 0.0);
        let want_monitor = self.monitor_deck.is_some();
        if want_monitor {
            self.mon_l.resize(frames, 0.0);
            self.mon_r.resize(frames, 0.0);
            self.mon_l.iter_mut().for_each(|s| *s = 0.0);
            self.mon_r.iter_mut().for_each(|s| *s = 0.0);
        }
        for deck in self.decks.iter_mut() {
            let monitored = want_monitor && Some(deck.id.as_str()) == self.monitor_deck.as_deref();
            if monitored {
                deck.render(&mut self.mix_l, &mut self.mix_r, Some((&mut self.mon_l, &mut self.mon_r)), frames);
            } else {
                deck.render(&mut self.mix_l, &mut self.mix_r, None, frames);
            }
        }
        self.monitor_peak = if want_monitor {
            peak(&self.mon_l).max(peak(&self.mon_r))
        } else {
            0.0
        };

        // master: limiter -> soft clip -> master gain
        let sr = self.sample_rate as f32;
        let attack_coef = if self.limiter.attack_ms <= 0.0 {
            0.0
        } else {
            (-1.0 / (self.limiter.attack_ms * 1e-3 * sr)).exp()
        };
        let release_coef = (-1.0 / (self.limiter.release_ms.max(0.001) * 1e-3 * sr)).exp();
        let master = db_to_gain(self.master_gain_db);
        let curve = &self.soft_clip_curve;
        let mut measured_peak = 0.0f32;
        debug_assert!(out.len() >= frames * 2);
        for i in 0..frames {
            let mut l = self.mix_l[i];
            let mut r = self.mix_r[i];
            let level_source = l.abs().max(r.abs());
            let level_db = 20.0 * (level_source.max(1e-9)).log10();
            let target = -self.limiter.gain_reduction_db(level_db);
            let coefficient = if target < self.limiter_gr_db { attack_coef } else { release_coef };
            self.limiter_gr_db = target + (self.limiter_gr_db - target) * coefficient;
            let gr = db_to_gain(self.limiter_gr_db);
            l *= gr;
            r *= gr;
            l = soft_clip(curve, l) * master;
            r = soft_clip(curve, r) * master;
            out[2 * i] = l;
            out[2 * i + 1] = r;
            measured_peak = measured_peak.max(l.abs()).max(r.abs());
        }
        self.master_peak = measured_peak;
        self.last_monitor = if want_monitor {
            Some((std::mem::take(&mut self.mon_l), std::mem::take(&mut self.mon_r)))
        } else {
            None
        };
    }

    /// Pre-fader monitor block of the last render (when a monitor deck is set).
    pub fn monitor_block(&self) -> Option<&(Vec<f32>, Vec<f32>)> {
        self.last_monitor.as_ref()
    }

    /// Test/demo helper: render `seconds` of interleaved stereo output.
    pub fn render_seconds(&mut self, seconds: f64) -> Vec<f32> {
        let total = (seconds * self.sample_rate as f64) as usize;
        let mut out = vec![0.0f32; total * 2];
        let block = 256;
        let mut offset = 0;
        while offset < total {
            let frames = block.min(total - offset);
            self.process_block(&mut out[offset * 2..(offset + frames) * 2], frames);
            offset += frames;
        }
        out
    }
}

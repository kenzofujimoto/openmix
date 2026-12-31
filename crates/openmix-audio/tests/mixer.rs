//! Mixer integration tests: synthetic 4-stem fixtures (through the real WAV
//! codec), isolation/mute/solo, EQ curves, crossfader, limiter, cues, loops,
//! key-lock, beat sync and cue monitoring — all measured on rendered audio.

use std::collections::HashMap;

use openmix_audio::{compute_peaks, db_to_gain, decode_wav, encode_wav, tone_energy, AudioEngine, CrossfaderCurve, DeckLoaded, EqBand, HotCueAction, IsolationMode};
use openmix_core::beatgrid::BeatGrid;
use openmix_core::types::{BeatQuantize, StemName};

const SR: u32 = 44_100;

fn tone(freq: f32, seconds: f32, amp: f32) -> Vec<f32> {
    (0..(seconds * SR as f32) as usize)
        .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / SR as f32).sin())
        .collect()
}

/// Build a stereo 16-bit WAV and decode it back, so fixtures travel the real
/// codec path like decoded stems do.
fn wav_tone(freq: f32, seconds: f32, amp: f32) -> openmix_audio::AudioBuffer {
    let samples = tone(freq, seconds, amp);
    let bytes = encode_wav(&[samples.clone(), samples], SR);
    let decoded = decode_wav(&bytes).unwrap();
    assert_eq!(decoded.sample_rate, SR);
    decoded
}

fn stem_fixtures(seconds: f32) -> HashMap<StemName, openmix_audio::AudioBuffer> {
    HashMap::from([
        (StemName::Vocals, wav_tone(1000.0, seconds, 0.5)),
        (StemName::Drums, wav_tone(5000.0, seconds, 0.4)),
        (StemName::Bass, wav_tone(80.0, seconds, 0.6)),
        (StemName::Other, wav_tone(300.0, seconds, 0.4)),
    ])
}

fn grid120() -> BeatGrid {
    BeatGrid { anchor_sec: 0.0, bpm: 120.0, beats_per_bar: 4, confidence: None }
}

fn master_interleaved(engine: &mut AudioEngine, seconds: f64) -> Vec<f32> {
    engine.render_seconds(seconds)
}

fn left_channel(interleaved: &[f32]) -> Vec<f32> {
    interleaved.chunks_exact(2).map(|pair| pair[0]).collect()
}

fn tail<'a>(samples: &'a [f32], keep: f32) -> &'a [f32] {
    &samples[(samples.len() as f32 * (1.0 - keep)) as usize..]
}

fn energy_at(samples: &[f32], freq: f32) -> f32 {
    tone_energy(tail(samples, 0.6), freq, SR as f32)
}

#[test]
fn all_four_stems_are_audible_then_isolation_drops_them() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded { track_id: "t".into(), full_mix: None, stems: stem_fixtures(4.0), grid: Some(grid120()) })
        .unwrap();
    deck.play(None);
    let out = left_channel(&master_interleaved(&mut engine, 1.0));
    assert!(energy_at(&out, 1000.0) > 0.3, "vocals audible");
    assert!(energy_at(&out, 5000.0) > 0.2, "drums audible");
    assert!(energy_at(&out, 80.0) > 0.3, "bass audible");
    assert!(energy_at(&out, 300.0) > 0.2, "other audible");

    let deck = engine.deck_mut("deck-1").unwrap();
    deck.set_isolation(IsolationMode::Vocals).unwrap();
    let out = left_channel(&master_interleaved(&mut engine, 1.0));
    assert!(energy_at(&out, 1000.0) > 0.3, "acapella keeps vocals");
    assert!(energy_at(&out, 5000.0) < 0.02, "drums gone");
    assert!(energy_at(&out, 80.0) < 0.02, "bass gone");
    assert!(energy_at(&out, 300.0) < 0.02, "other gone");

    let deck = engine.deck_mut("deck-1").unwrap();
    deck.set_isolation(IsolationMode::Instrumental).unwrap();
    let out = left_channel(&master_interleaved(&mut engine, 1.0));
    assert!(energy_at(&out, 1000.0) < 0.02, "vocals gone");
    assert!(energy_at(&out, 80.0) > 0.3, "instrumental keeps bass");
}

#[test]
fn mute_and_solo_are_gain_events_not_seeks() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded { track_id: "t".into(), full_mix: None, stems: stem_fixtures(3.0), grid: None })
        .unwrap();
    deck.play(Some(0.5));
    let before = engine.deck("deck-1").unwrap().position();
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.set_stem_mute(StemName::Drums, true).unwrap();
    let out = left_channel(&master_interleaved(&mut engine, 0.5));
    let after = engine.deck("deck-1").unwrap().position();
    assert!(after > before, "playhead kept moving");
    assert!(energy_at(&out, 5000.0) < 0.02, "drums muted");
    assert!(energy_at(&out, 1000.0) > 0.3, "vocals survived the mute");

    let deck = engine.deck_mut("deck-1").unwrap();
    deck.set_stem_mute(StemName::Drums, false).unwrap();
    assert!(deck.toggle_stem_solo(StemName::Bass).unwrap());
    let out = left_channel(&master_interleaved(&mut engine, 0.5));
    assert!(energy_at(&out, 80.0) > 0.3, "soloed bass audible");
    assert!(energy_at(&out, 1000.0) < 0.02, "non-solo stems silent");
    assert_eq!(engine.deck("deck-1").unwrap().soloed_stems(), [StemName::Bass]);
}

#[test]
fn eq_kills_bass_band_without_touching_the_mids() {
    let mut engine = AudioEngine::new(SR);
    let stems = stem_fixtures(2.0);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded { track_id: "t".into(), full_mix: None, stems, grid: None }).unwrap();
    deck.play(None);
    deck.set_eq_knob(EqBand::Low, -1.0); // hard kill
    let out = left_channel(&master_interleaved(&mut engine, 1.0));
    assert!(energy_at(&out, 80.0) < 0.05, "low band killed: {}", energy_at(&out, 80.0));
    assert!(energy_at(&out, 1000.0) > 0.3, "mids untouched");
    assert!(energy_at(&out, 5000.0) > 0.2, "highs untouched");
}

#[test]
fn full_mix_deck_rejects_stem_edits_but_plays() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-2").unwrap();
    deck.load(DeckLoaded {
        track_id: "own-file".into(),
        full_mix: Some(wav_tone(440.0, 2.0, 0.7)),
        stems: HashMap::new(),
        grid: None,
    })
    .unwrap();
    assert!(!deck.has_stem_path());
    assert!(deck.set_isolation(IsolationMode::Vocals).is_err());
    deck.play(None);
    let out = left_channel(&master_interleaved(&mut engine, 0.5));
    // 0.7 tone through the centre crossfader: 0.7 * cos(pi/4) = 0.495
    assert!(energy_at(&out, 440.0) > 0.45);
}

#[test]
fn crossfader_is_equal_power_and_endpoints_silence_the_off_deck() {
    let mut engine = AudioEngine::new(SR);
    engine.set_crossfader_curve(CrossfaderCurve::ConstantPower);
    engine.deck_mut("deck-1").unwrap().load(DeckLoaded {
        track_id: "a".into(),
        full_mix: Some(wav_tone(1000.0, 2.0, 0.7)),
        stems: HashMap::new(),
        grid: None,
    }).unwrap();
    engine.deck_mut("deck-2").unwrap().load(DeckLoaded {
        track_id: "b".into(),
        full_mix: Some(wav_tone(2000.0, 2.0, 0.7)),
        stems: HashMap::new(),
        grid: None,
    }).unwrap();
    engine.deck_mut("deck-1").unwrap().play(None);
    engine.deck_mut("deck-2").unwrap().play(None);

    engine.set_crossfader(0.0);
    let out = left_channel(&master_interleaved(&mut engine, 0.6));
    assert!(energy_at(&out, 1000.0) > 0.6 && energy_at(&out, 2000.0) < 0.02, "hard left = A only");

    engine.set_crossfader(1.0);
    let out = left_channel(&master_interleaved(&mut engine, 0.6));
    assert!(energy_at(&out, 2000.0) > 0.6 && energy_at(&out, 1000.0) < 0.02, "hard right = B only");

    engine.set_crossfader(0.5);
    let out = left_channel(&master_interleaved(&mut engine, 0.6));
    let e1 = energy_at(&out, 1000.0);
    let e2 = energy_at(&out, 2000.0);
    let target = 0.7 * (db_to_gain(-3.01)) as f32; // cos(pi/4)
    assert!((e1 - target).abs() < 0.08, "A at centre {e1}, expected ~{target}");
    assert!((e2 - target).abs() < 0.08, "B at centre {e2}");
}

#[test]
fn limiter_and_soft_clip_hold_the_master_below_full_scale() {
    let mut engine = AudioEngine::new(SR);
    engine.deck_mut("deck-1").unwrap().load(DeckLoaded {
        track_id: "hot".into(),
        // raw f32 buffer: the WAV codec would clamp a >1.0 tone to full scale
        full_mix: Some(mono_buffer(tone(1000.0, 2.0, 1.4))), // already over 0 dBFS
        stems: HashMap::new(),
        grid: None,
    }).unwrap();
    engine.set_crossfader(0.0); // full level on deck A, so the hot tone reaches the limiter
    engine.deck_mut("deck-1").unwrap().play(None);
    let out = master_interleaved(&mut engine, 1.0);
    let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak <= 1.0, "master clipped at {peak}");
    assert!(peak > 0.6, "signal survived: {peak}");
    assert!(engine.limiter_reduction_db() > 1.0, "limiter is working");
}

#[test]
fn master_gain_db_moves_the_whole_bus() {
    let mut engine = AudioEngine::new(SR);
    engine.deck_mut("deck-1").unwrap().load(DeckLoaded {
        track_id: "g".into(),
        full_mix: Some(wav_tone(1000.0, 2.0, 0.7)),
        stems: HashMap::new(),
        grid: None,
    }).unwrap();
    engine.deck_mut("deck-1").unwrap().play(None);
    let full = energy_at(&left_channel(&master_interleaved(&mut engine, 0.6)), 1000.0);
    engine.deck_mut("deck-1").unwrap().seek(0.0);
    engine.set_master_gain_db(-6.0);
    let half = energy_at(&left_channel(&master_interleaved(&mut engine, 0.6)), 1000.0);
    assert!((half / full - 0.5).abs() < 0.05, "{half} vs {full}");
}

#[test]
fn hot_cues_arm_recall_and_play() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "cues".into(),
        full_mix: Some(mono_buffer(tone(440.0, 5.0, 0.5))),
        stems: HashMap::new(),
        grid: Some(grid120()),
    })
    .unwrap();

    // first press on an empty slot arms the cue at the current position
    assert_eq!(deck.trigger_hot_cue(0).unwrap(), HotCueAction::Armed);
    assert!(!deck.is_playing(), "arming must not start playback");
    deck.set_hot_cue(1, Some(1.21), true).unwrap();
    assert_eq!(deck.hot_cue(1), Some(1.0)); // quantized to the 120 BPM grid
    assert_eq!(deck.hot_cue(0), Some(0.0));
    assert!(deck.set_hot_cue(9, None, false).is_err());
    assert!(deck.set_hot_cue(0, Some(-1.0), false).unwrap().is_none());

    deck.play(None);
    assert!(deck.is_playing());
    assert_eq!(deck.trigger_hot_cue(1).unwrap(), HotCueAction::RecallPause);
    assert!(!deck.is_playing());
    assert_eq!(deck.position(), 1.0);
    assert_eq!(deck.trigger_hot_cue(1).unwrap(), HotCueAction::CuePlay);
    assert!(deck.is_playing());

    deck.clear_hot_cue(1).unwrap();
    assert_eq!(deck.hot_cue(1), None);
}

fn mono_buffer(samples: Vec<f32>) -> openmix_audio::AudioBuffer {
    openmix_audio::AudioBuffer::mono(samples, SR)
}

#[test]
fn four_beat_loop_wraps_and_roll_exits_restore_the_grid() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "loop".into(),
        full_mix: Some(mono_buffer(tone(440.0, 6.0, 0.5))),
        stems: HashMap::new(),
        grid: Some(grid120()),
    })
    .unwrap();
    deck.seek(1.5); // beat 3
    let loop_state = deck.set_loop_beats(4).unwrap();
    assert!((loop_state.start_sec - 1.5).abs() < 1e-9);
    assert!((loop_state.end_sec - 3.5).abs() < 1e-9);
    deck.seek(1.5);
    deck.play(None);
    let out = left_channel(&master_interleaved(&mut engine, 4.0));
    // 4 s later: (1.5 + 4.0 - 1.5) % 2.0 + 1.5 = 1.5 exactly
    let position = engine.deck("deck-1").unwrap().position();
    assert!((position - 1.5).abs() < 0.02, "loop wrap position {position}");
    assert!(out.iter().any(|s| s.abs() > 0.2), "still rendering audio");

    engine.deck_mut("deck-1").unwrap().retrigger_loop();
    assert_eq!(engine.deck("deck-1").unwrap().position(), 1.5);

    engine.deck_mut("deck-1").unwrap().exit_loop(true);
    assert_eq!(engine.deck("deck-1").unwrap().loop_state(), None);
    assert!((engine.deck("deck-1").unwrap().position() - 3.5).abs() < 1e-9);
    assert!(engine.deck_mut("deck-1").unwrap().set_loop_beats(0).is_err());
}

#[test]
fn vinyl_pitch_shifts_the_key_and_keylock_does_not() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "pl".into(),
        full_mix: Some(mono_buffer(tone(1000.0, 6.0, 0.6))),
        stems: HashMap::new(),
        grid: Some(grid120()),
    })
    .unwrap();

    // vinyl: key follows tempo
    deck.set_keylock(false);
    deck.set_pitch_percent(8.0);
    deck.play(Some(0.0));
    let out = left_channel(&master_interleaved(&mut engine, 1.0));
    let mut crossings = 0;
    let window = tail(&out, 0.5);
    for pair in window.windows(2) {
        if pair[0] <= 0.0 && pair[1] > 0.0 {
            crossings += 1;
        }
    }
    let hz = crossings as f64 * SR as f64 / window.len() as f64;
    assert!((hz - 1080.0).abs() < 12.0, "vinyl measured {hz} Hz");

    // key-lock: tempo changes, pitch holds, transport advances faster
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.set_keylock(true);
    deck.set_pitch_percent(8.0);
    deck.seek(0.0);
    deck.play(None);
    let out = left_channel(&master_interleaved(&mut engine, 1.0));
    let mut crossings = 0;
    let window = tail(&out, 0.4);
    for pair in window.windows(2) {
        if pair[0] <= 0.0 && pair[1] > 0.0 {
            crossings += 1;
        }
    }
    let hz = crossings as f64 * SR as f64 / window.len() as f64;
    assert!((hz - 1000.0).abs() < 25.0, "keylock measured {hz} Hz");
    let advanced = engine.deck("deck-1").unwrap().position();
    assert!((advanced - 1.08).abs() < 0.06, "keylock advanced {advanced}s in 1s");
    // pitch fader clamps at +/- 8 %
    assert_eq!(deck_set_pitch(&mut engine, 30.0), 8.0);
    assert_eq!(deck_set_pitch(&mut engine, -30.0), -8.0);
}

fn deck_set_pitch(engine: &mut AudioEngine, value: f64) -> f64 {
    engine.deck_mut("deck-1").unwrap().set_pitch_percent(value)
}

#[test]
fn beat_sync_matches_tempo_and_phase_within_one_beat() {
    let mut engine = AudioEngine::new(SR);
    // leader 128 BPM, follower 120 BPM — exactly +6.67 %
    let leader = BeatGrid { anchor_sec: 0.5, bpm: 128.0, beats_per_bar: 4, confidence: None };
    let follower = BeatGrid { anchor_sec: 0.25, bpm: 120.0, beats_per_bar: 4, confidence: None };
    engine.deck_mut("deck-1").unwrap().load(DeckLoaded {
        track_id: "leader".into(),
        full_mix: Some(mono_buffer(tone(440.0, 8.0, 0.5))),
        stems: HashMap::new(),
        grid: Some(leader),
    }).unwrap();
    engine.deck_mut("deck-2").unwrap().load(DeckLoaded {
        track_id: "follower".into(),
        full_mix: Some(mono_buffer(tone(880.0, 8.0, 0.5))),
        stems: HashMap::new(),
        grid: Some(follower),
    }).unwrap();
    engine.deck_mut("deck-1").unwrap().play(Some(1.0));
    engine.deck_mut("deck-2").unwrap().play(Some(2.31));

    let report = engine.sync_deck("deck-2", "deck-1", BeatQuantize::Beat).unwrap();
    assert!((report.pitch_percent - 6.666_666_666_666).abs() < 0.001, "{report:?}");
    assert!(!report.clamped);

    let leader_bpm = engine.deck("deck-1").unwrap().effective_bpm().unwrap();
    let follower_bpm = engine.deck("deck-2").unwrap().effective_bpm().unwrap();
    assert!((leader_bpm - follower_bpm).abs() < 1e-9, "{leader_bpm} vs {follower_bpm}");

    // beat phases line up right after sync
    let phase = |engine: &AudioEngine, id: &str| -> f64 {
        let deck = engine.deck(id).unwrap();
        let grid = deck.grid().unwrap();
        let beats = (deck.position() - grid.anchor_sec) / (60.0 / grid.bpm);
        beats - beats.floor()
    };
    let diff = (phase(&engine, "deck-1") - phase(&engine, "deck-2")).abs();
    assert!(diff < 0.05 || (1.0 - diff) < 0.05, "phase diff {diff}");

    // ... and stay aligned while both keep running
    let _ = master_interleaved(&mut engine, 2.0);
    let diff = (phase(&engine, "deck-1") - phase(&engine, "deck-2")).abs();
    assert!(diff < 0.1 || (1.0 - diff) < 0.1, "phase drifted to {diff} after 2 s");

    // sync errors surface instead of corrupting state
    assert!(engine.sync_deck("deck-2", "deck-2", BeatQuantize::Beat).is_err());
    assert!(engine.sync_deck("ghost", "deck-1", BeatQuantize::Beat).is_err());
}

#[test]
fn monitor_bus_is_pre_fader() {
    let mut engine = AudioEngine::new(SR);
    engine.deck_mut("deck-1").unwrap().load(DeckLoaded {
        track_id: "cue".into(),
        full_mix: Some(mono_buffer(tone(660.0, 3.0, 0.6))),
        stems: HashMap::new(),
        grid: None,
    }).unwrap();
    engine.deck_mut("deck-1").unwrap().play(None);
    engine.deck_mut("deck-1").unwrap().set_volume_db(-60.0); // channel fader down
    engine.set_monitor_deck(Some("deck-1".to_string()));
    let out = master_interleaved(&mut engine, 0.5);
    let monitor = engine.monitor_block().expect("monitor captured");
    let master_energy = energy_at(&left_channel(&out), 660.0);
    let monitor_energy = energy_at(tail(&monitor.0, 0.6), 660.0);
    assert!(master_energy < 0.01, "master faded out ({master_energy})");
    assert!(monitor_energy > 0.3, "cue still audible in headphones ({monitor_energy})");
    assert!(engine.monitor_peak() > 0.3);
}

#[test]
fn stems_arrive_mid_playback_from_the_anticipatory_layer() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "grow".into(),
        full_mix: Some(mono_buffer(tone(1000.0, 6.0, 0.5))),
        stems: HashMap::new(),
        grid: None,
    })
    .unwrap();
    deck.play(None);
    let _ = master_interleaved(&mut engine, 0.5);
    let position = engine.deck("deck-1").unwrap().position();
    assert!(position > 0.4);

    engine.deck_mut("deck-1").unwrap().attach_stems(stem_fixtures(6.0)).unwrap();
    assert!(engine.deck("deck-1").unwrap().has_stem_path());
    assert!((engine.deck("deck-1").unwrap().position() - position).abs() < 0.05, "playhead preserved");
    let out = left_channel(&master_interleaved(&mut engine, 0.5));
    assert!(energy_at(&out, 1000.0) > 0.3, "vocals stem playing seamlessly");
    assert!(energy_at(&out, 80.0) > 0.3, "bass stem present too");
    // and from now on isolation works on this deck
    engine.deck_mut("deck-1").unwrap().set_isolation(IsolationMode::Vocals).unwrap();
    let out = left_channel(&master_interleaved(&mut engine, 0.5));
    assert!(energy_at(&out, 80.0) < 0.02);
}

#[test]
fn transport_finishes_at_end_of_track() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "short".into(),
        full_mix: Some(mono_buffer(tone(440.0, 0.4, 0.5))),
        stems: HashMap::new(),
        grid: None,
    })
    .unwrap();
    deck.play(None);
    let _ = master_interleaved(&mut engine, 1.0);
    let deck = engine.deck("deck-1").unwrap();
    assert!(!deck.is_playing());
    assert!((deck.position() - 0.4).abs() < 0.05);
}

#[test]
fn grid_edit_preserves_the_musical_position() {
    let mut engine = AudioEngine::new(SR);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "grid".into(),
        full_mix: Some(mono_buffer(tone(440.0, 8.0, 0.5))),
        stems: HashMap::new(),
        grid: Some(grid120()),
    })
    .unwrap();
    deck.seek(2.0); // beat 4 at 120 BPM
    // nudge the grid 50 ms late (anchor 0.05): beat 4 must move to 2.05
    deck.set_grid(Some(BeatGrid { anchor_sec: 0.05, ..grid120() })).unwrap();
    assert!((deck.position() - 2.05).abs() < 1e-9, "position {}", deck.position());
    assert!(deck.set_grid(Some(BeatGrid { bpm: 10.0, ..grid120() })).is_err(), "invalid grid rejected");
    // loops rescale with the grid too
    deck.seek(0.05);
    let loop_state = deck.set_loop_beats(8).unwrap();
    assert!((loop_state.start_sec - 0.05).abs() < 1e-9);
    deck.set_grid(Some(BeatGrid { anchor_sec: 0.15, bpm: 60.0, beats_per_bar: 4, confidence: None })).unwrap();
    let after = deck.loop_state().unwrap();
    assert!((after.start_sec - 0.15).abs() < 1e-6, "loop start {}", after.start_sec);
    assert_eq!(after.beats, 8);
}

#[test]
fn waveform_peaks_come_from_the_same_buffers_the_engine_reads() {
    let buffer = mono_buffer(tone(500.0, 1.0, 0.8));
    let wave = compute_peaks(&buffer, 50);
    assert_eq!(wave.columns.len(), 50);
    assert!(wave.columns.iter().all(|column| column.max > 0.5));
}

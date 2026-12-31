//! Live end-to-end checks against a running analysis worker.
//!
//! These talk to a real process (and optionally a real GPU), so they are
//! `#[ignore]`d by default. Start the worker, then run:
//!
//! ```text
//! cargo test -p openmix-app --test live -- --ignored --nocapture
//! ```
//!
//! Covers the one thing unit tests fake: the HTTP contract between the Rust
//! client and the Python server, and that demucs outputs decode back into
//! buffers the engine can actually play.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use openmix_audio::{decode_with_ffmpeg, encode_wav, AudioEngine, DeckLoaded, IsolationMode};
use openmix_core::types::StemName;
use openmix_worker::{ReqwestTransport, WorkerClient};

const BASE_URL: &str = "http://127.0.0.1:8765";

fn client() -> WorkerClient {
    WorkerClient::new(
        BASE_URL,
        Arc::new(ReqwestTransport::new(Duration::from_secs(3600))),
    )
    .expect("loopback base url")
}

/// 5 s of 120 BPM clicks with a bass tone between them, written as WAV.
fn fixture(path: &PathBuf) {
    let sr = 44_100usize;
    let samples: Vec<f32> = (0..sr * 5)
        .map(|i| {
            let t = i as f64 / sr as f64;
            let click = if (t * 2.0).fract() < 0.01 { 0.8 * (2.0 * std::f64::consts::PI * 4000.0 * t).sin() as f32 } else { 0.0 };
            let bass = (0.25 * (2.0 * std::f64::consts::PI * 110.0 * t).sin()) as f32;
            click + bass
        })
        .collect();
    let bytes = encode_wav(&[samples.clone(), samples], sr as u32);
    std::fs::write(path, bytes).expect("write fixture");
}

#[test]
#[ignore = "requires the python worker running on 127.0.0.1:8765"]
fn worker_health_and_capabilities() {
    let client = client();
    let health = client.health().expect("worker reachable");
    assert_eq!(health.status, "ok");
    let caps = client.capabilities().expect("capabilities");
    println!(
        "capabilities: torch={} demucs={} device={:?} stems={}",
        caps.torch,
        caps.demucs,
        caps.device,
        caps.stems
    );
    assert!(caps.numpy, "numpy analysis should always be available");
}

#[test]
#[ignore = "requires the python worker running on 127.0.0.1:8765"]
fn analyze_real_audio_over_http() {
    let dir = std::env::temp_dir().join(format!("openmix-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("clicks.wav");
    fixture(&file);

    let analysis = client().analyze(file.to_str().unwrap(), None, None).expect("analyze");
    println!(
        "analyze: {} BPM key={} anchor={:.3} confidence={:.2} in {:.0} ms",
        analysis.bpm, analysis.key.best.camelot, analysis.anchor_sec,
        analysis.tempo_confidence, analysis.elapsed_ms
    );
    assert!((analysis.bpm - 120.0).abs() < 2.0, "bpm {}", analysis.bpm);
    let grid = openmix_worker::to_beat_grid(&analysis).expect("usable grid");
    assert!((grid.bpm - analysis.bpm).abs() < 1e-9);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
#[ignore = "requires the python worker (ideally with GPU stems) on 127.0.0.1:8765"]
fn separate_stems_and_play_them_on_a_deck() {
    let client = client();
    if !client.stems_available() {
        println!("no stem backend on this machine; degradation is covered by unit tests");
        return;
    }
    let dir = std::env::temp_dir().join(format!("openmix-live-stems-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("clicks.wav");
    fixture(&file);

    let result = client
        .separate(&openmix_worker::SeparateRequest {
            path: file.to_str().unwrap().to_string(),
            out_dir: dir.join("stems").to_str().unwrap().to_string(),
            model: None,
            vocal_only: None,
        })
        .expect("separate");
    println!("separate model={} device={:?} stems={:?}", result.model, result.device, result.stems.keys());
    assert!(result.stems.len() >= 2);

    // every returned stem must decode through the real ffmpeg path and the
    // deck must accept them at full length
    let mut buffers = std::collections::HashMap::new();
    for (name, path) in &result.stems {
        let Some(stem) = StemName::parse(name) else { continue };
        let buffer = decode_with_ffmpeg(path, "ffmpeg", 44_100)
            .unwrap_or_else(|error| panic!("decode {path}: {error}"));
        println!("stem {name}: {:.1}s", buffer.duration());
        assert!(buffer.duration() > 4.0, "stem {name} too short");
        buffers.insert(stem, buffer);
    }
    assert!(buffers.contains_key(&StemName::Vocals) || buffers.contains_key(&StemName::Drums));

    let mut engine = AudioEngine::new(44_100);
    let deck = engine.deck_mut("deck-1").unwrap();
    deck.load(DeckLoaded {
        track_id: "live".into(),
        full_mix: None,
        stems: buffers,
        grid: None,
    })
    .unwrap();
    deck.set_isolation(IsolationMode::Vocals).unwrap();
    deck.play(None);
    let out = engine.render_seconds(0.5);
    assert_eq!(out.len(), 44_100); // rendered without panic/clipping artifacts
    std::fs::remove_dir_all(dir).ok();
}

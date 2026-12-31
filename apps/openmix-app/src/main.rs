//! OpenMix desktop app: egui UI driving the Rust audio engine, the SQLite
//! library and the resumable job pipeline. No Electron, no webview — the audio
//! graph and the UI are the same native process (cpal + egui).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Child;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use openmix_audio::{
    decode_wav, AudioBuffer, AudioEngine, CrossfaderCurve, DeckLoaded, EqBand, IsolationMode,
    OutputStream, Waveform,
};
use openmix_core::beatgrid::BeatGrid;
use openmix_core::keys::{format_camelot, harmonic_compatibility, parse_camelot};
use openmix_core::types::{SearchQuery, StemName, TrackMetadata, TrackSource};
use openmix_library::{AnalysisRow, Library};
use openmix_pipeline::{Home, JobEvent, JobState, Pipeline, SqliteQueue};
use openmix_sources::{
    DeezerSource, InternetArchiveOptions, InternetArchiveSource, LocalFolderSource,
    LocalFolderSourceOptions, ReqwestFetcher, SoundCloudOptions, SoundCloudSource, SourceRegistry,
    YtdlpSource, YtdlpSourceOptions,
};
use openmix_worker::WorkerClient;
use rusqlite::Connection;

mod processors;
use processors::{FfmpegAudio, HttpCopyDownloader, RegistryResolverBridge, WorkerAnalyzer};

const SAMPLE_RATE_FALLBACK: u32 = 44_100;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([1080.0, 700.0])
            .with_title("OpenMix"),
        ..Default::default()
    };
    eframe::run_native(
        "OpenMix",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc.egui_ctx.clone())))),
    )
}

struct DeckSlot {
    engine_id: String,
    label: &'static str,
    track: Option<TrackMetadata>,
    analysis: Option<AnalysisRow>,
    waveform: Option<Waveform>,
    stems_ready: bool,
    loading: bool,
}

enum LoadRequest {
    Track { index: usize, track: TrackMetadata },
    Stems { index: usize, track_id: String },
}

enum LoadResult {
    Track {
        index: usize,
        track: TrackMetadata,
        buffer: AudioBuffer,
    },
    Stems {
        index: usize,
        stems: HashMap<StemName, AudioBuffer>,
    },
    Failed {
        request_label: String,
        error: String,
    },
}

struct App {
    engine: Arc<Mutex<AudioEngine>>,
    library: Arc<Mutex<Library>>,
    pipeline: Arc<Mutex<Pipeline<SqliteQueue>>>,
    registry: Arc<SourceRegistry>,
    /// Set only when the grey-zone yt-dlp bridge is enabled; a pasted URL in
    /// the search field resolves through it (no catalog search on purpose).
    ytdlp_bridge: Option<Arc<YtdlpSource>>,
    events: Arc<Mutex<VecDeque<JobEvent>>>,
    decks: [DeckSlot; 2],
    search_text: String,
    results: Vec<TrackMetadata>,
    search_note: String,
    status_line: String,
    crossfader: f64,
    curve: CrossfaderCurve,
    master_db: f32,
    load_tx: Sender<LoadRequest>,
    load_rx: Receiver<LoadResult>,
    search_tx: Sender<Vec<TrackMetadata>>,
    search_rx: Receiver<Vec<TrackMetadata>>,
    seen_event_len: usize,
    _worker: Option<Child>,
    // the stream is owned by its playback thread; this receiver keeps the
    // alive-status handshake (cpal::Stream is not Send on every platform).
    _playback: Receiver<bool>,
}

impl App {
    fn new(ctx: egui::Context) -> Self {
        let home = Home::detect();
        let db_path = home.root.join("library.sqlite");
        let library = Arc::new(Mutex::new(
            Library::open(&db_path).expect("cannot open the openmix library database"),
        ));
        let queue = SqliteQueue::new(Connection::open(&db_path).expect("cannot open the jobs database"));

        // --- sources -------------------------------------------------------------
        let http: Arc<dyn openmix_sources::JsonFetcher> = Arc::new(ReqwestFetcher::new("sources"));
        let mut registry = SourceRegistry::default();
        let music_dir = std::env::var_os("OPENMIX_MUSIC_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Music")))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Music")));
        if let Some(dir) = music_dir.filter(|dir| dir.exists()) {
            let local = LocalFolderSource::new(LocalFolderSourceOptions {
                probe: Some(LocalFolderSource::default_probe()),
                ..LocalFolderSourceOptions::new(dir)
            })
            .expect("valid music dir");
            let _ = registry.register(Arc::new(local), openmix_sources::PRIORITY_LOCAL);
        }
        let _ = registry.register(Arc::new(DeezerSource::new(Arc::clone(&http))), openmix_sources::PRIORITY_DEEZER);
        // Internet Archive: open search API, full-length audio, no key needed.
        let _ = registry.register(
            Arc::new(InternetArchiveSource::new(Arc::clone(&http), InternetArchiveOptions::default())),
            openmix_sources::PRIORITY_ARCHIVE,
        );
        // SoundCloud: official API, but only legacy client ids exist since
        // 2023, so it stays opt-in like Jamendo.
        if let Ok(client_id) = std::env::var("SOUNDCLOUD_CLIENT_ID") {
            if let Ok(soundcloud) = SoundCloudSource::new(Arc::clone(&http), SoundCloudOptions { client_id }) {
                let _ = registry.register(Arc::new(soundcloud), openmix_sources::PRIORITY_SOUNDCLOUD);
            }
        }
        // Spotify (grey zone, user decision 2026-12-31): double-gated, needs a
        // registered app client_id and a Premium account; first search opens
        // the browser for OAuth. See docs/LEGAL.md §1.
        if std::env::var("OPENMIX_ALLOW_SPOTIFY").as_deref() == Ok("1") {
            if let Ok(source) = openmix_spotify::SpotifySource::new(openmix_spotify::SpotifySourceOptions {
                enabled: true,
                data_dir: Some(home.root.join("spotify")),
                ..Default::default()
            }) {
                let _ = registry.register(Arc::new(source), openmix_sources::PRIORITY_GREY_ZONE);
            }
        }
        if let Ok(client_id) = std::env::var("JAMENDO_CLIENT_ID") {
            if let Ok(jamendo) = openmix_sources::JamendoSource::new(
                Arc::clone(&http),
                openmix_sources::JamendoOptions { client_id, ..Default::default() },
            ) {
                let _ = registry.register(Arc::new(jamendo), openmix_sources::PRIORITY_JAMENDO);
            }
        }
        // yt-dlp bridge (grey zone, off by default): paste a specific URL into
        // the search field and the full track resolves through it. No catalog
        // search, no bulk anything — see docs/LEGAL.md.
        let mut ytdlp_bridge: Option<Arc<YtdlpSource>> = None;
        if std::env::var("OPENMIX_ALLOW_YTDLP").as_deref() == Ok("1") {
            if let Ok(source) = YtdlpSource::new(YtdlpSourceOptions { enabled: true, ..Default::default() }) {
                let source = Arc::new(source);
                ytdlp_bridge = Some(Arc::clone(&source));
                let _ = registry.register(source, openmix_sources::PRIORITY_GREY_ZONE);
            }
        }
        let registry = Arc::new(registry);

        // --- optional python analysis worker ---------------------------------------
        let worker = processors::spawn_python_worker();
        let worker_client = Arc::new(
            WorkerClient::new(
                "http://127.0.0.1:8765",
                Arc::new(openmix_worker::ReqwestTransport::new(std::time::Duration::from_secs(3600))),
            )
            .expect("loopback url"),
        );

        // --- engine + output device --------------------------------------------------
        let sample_rate = OutputStream::devices()
            .into_iter()
            .next()
            .map(|(_, rate)| rate)
            .unwrap_or(SAMPLE_RATE_FALLBACK);
        let engine = Arc::new(Mutex::new(AudioEngine::with_decks(sample_rate, 2)));

        let pipeline = Arc::new(Mutex::new(Pipeline {
            queue,
            library: Arc::clone(&library),
            resolver: Arc::new(RegistryResolverBridge {
                registry: Arc::clone(&registry),
                library: Arc::clone(&library),
            }),
            downloader: Arc::new(HttpCopyDownloader),
            analyzer: Arc::new(WorkerAnalyzer { client: worker_client }),
            audio: Arc::new(FfmpegAudio),
            home,
            stale_running_ms: 120_000,
            waveform_columns: 1200,
        }));

        let events = Arc::new(Mutex::new(VecDeque::new()));

        // pipeline worker thread: drain jobs, publish events, repaint
        {
            let (pipeline, events, ctx) = (Arc::clone(&pipeline), Arc::clone(&events), ctx.clone());
            thread::spawn(move || loop {
                let mut produced = false;
                for _ in 0..4 {
                    let outcome = pipeline.lock().expect("pipeline poisoned").run_next();
                    match outcome {
                        Ok(Some(outcome)) => {
                            let mut queue = events.lock().expect("events poisoned");
                            queue.extend(outcome.events);
                            while queue.len() > 300 {
                                queue.pop_front();
                            }
                            produced = true;
                        }
                        Ok(None) => break,
                        Err(error) => {
                            eprintln!("pipeline error: {error}");
                            break;
                        }
                    }
                }
                let _ = produced;
                thread::sleep(std::time::Duration::from_millis(150));
                ctx.request_repaint();
            });
        }

        let decks = [
            DeckSlot {
                engine_id: "deck-1".into(),
                label: "Deck A",
                track: None,
                analysis: None,
                waveform: None,
                stems_ready: false,
                loading: false,
            },
            DeckSlot {
                engine_id: "deck-2".into(),
                label: "Deck B",
                track: None,
                analysis: None,
                waveform: None,
                stems_ready: false,
                loading: false,
            },
        ];

        // loader thread: everything that touches the network or ffmpeg lives here
        let (load_tx, load_rx_in) = channel::<LoadRequest>();
        let (result_tx, load_rx) = channel::<LoadResult>();
        {
            let registry = Arc::clone(&registry);
            let library = Arc::clone(&library);
            let engine = Arc::clone(&engine);
            let pipeline = Arc::clone(&pipeline);
            thread::spawn(move || {
                while let Ok(request) = load_rx_in.recv() {
                    match request {
                        LoadRequest::Track { index, track } => {
                            let label = track.title.clone();
                            let track_id = track.id.clone();
                            let outcome = (|| -> Result<LoadResult, String> {
                                let handle = registry
                                    .get_stream_url(&track.id)
                                    .map_err(|error| error.to_string())?;
                                let rate = engine.lock().expect("engine poisoned").sample_rate();
                                let buffer = processors::load_audio(&handle, rate)?;
                                Ok(LoadResult::Track { index, track, buffer })
                            })();
                            match outcome {
                                Ok(result) => {
                                    let _ = pipeline
                                        .lock()
                                        .expect("pipeline poisoned")
                                        .prepare_track(&track_id, 1);
                                    let _ = result_tx.send(result);
                                }
                                Err(error) => {
                                    let _ = result_tx.send(LoadResult::Failed { request_label: label, error });
                                }
                            }
                            let _ = &library;
                        }
                        LoadRequest::Stems { index, track_id } => {
                            let outcome = (|| -> Result<LoadResult, String> {
                                let set = library
                                    .lock()
                                    .expect("library poisoned")
                                    .stem_set(&track_id)
                                    .map_err(|error| error.to_string())?
                                    .ok_or_else(|| "no stem set registered".to_string())?;
                                let mut stems = HashMap::new();
                                for (name, path, _gain) in set.2 {
                                    let stem = StemName::parse(&name).ok_or_else(|| format!("unknown stem {name}"))?;
                                    let bytes = std::fs::read(&path).map_err(|error| format!("{path}: {error}"))?;
                                    stems.insert(stem, decode_wav(&bytes).map_err(|error| error)?);
                                }
                                Ok(LoadResult::Stems { index, stems })
                            })();
                            let _ = result_tx.send(outcome.unwrap_or_else(|error| LoadResult::Failed {
                                request_label: format!("stems:{track_id}"),
                                error,
                            }));
                        }
                    }
                }
            });
        }

        let (playback_tx, playback_rx) = channel::<bool>();
        let engine_for_audio = Arc::clone(&engine);
        thread::spawn(move || match OutputStream::open_default(engine_for_audio) {
            Ok(_stream) => {
                let _ = playback_tx.send(true);
                // the cpal stream must keep being owned by a live thread
                loop {
                    thread::park();
                }
            }
            Err(error) => {
                eprintln!("no audio output available: {error}");
                drop(playback_tx);
            }
        });
        let (search_tx, search_rx) = channel();

        Self {
            engine,
            library,
            pipeline,
            registry,
            ytdlp_bridge,
            events,
            decks,
            search_text: String::new(),
            results: Vec::new(),
            search_note: "search your library or paste a local path".into(),
            status_line: String::new(),
            crossfader: 0.5,
            curve: CrossfaderCurve::ConstantPower,
            master_db: 0.0,
            load_tx,
            load_rx,
            search_tx,
            search_rx,
            seen_event_len: 0,
            _worker: worker,
            _playback: playback_rx,
        }
    }

    fn refresh_analysis(&mut self, index: usize) {
        let Some(track) = self.decks[index].track.as_ref() else { return };
        let track_id = track.id.clone();
        let analysis = self
            .library
            .lock()
            .expect("library poisoned")
            .analysis(&track_id)
            .ok()
            .flatten();
        if let Some(row) = analysis {
            let grid = BeatGrid {
                anchor_sec: row.beat_anchor_sec,
                bpm: row.bpm,
                beats_per_bar: row.beats_per_bar,
                confidence: row.confidence,
            };
            let engine = Arc::clone(&self.engine);
            let deck_id = self.decks[index].engine_id.clone();
            if let Ok(mut guard) = engine.lock() {
                if let Some(deck) = guard.deck_mut(&deck_id) {
                    if deck.grid().map(|current| current.bpm) != Some(grid.bpm) {
                        let _ = deck.set_grid(Some(grid));
                    }
                }
            }
            self.decks[index].analysis = Some(row);
        }
    }

    fn on_events(&mut self) {
        let drained: Vec<JobEvent> = {
            let queue = self.events.lock().expect("events poisoned");
            if queue.len() > self.seen_event_len {
                let extra = queue.len() - self.seen_event_len;
                queue.range(queue.len() - extra..).cloned().collect()
            } else {
                Vec::new()
            }
        };
        for event in drained {
            match (event.kind.as_str(), event.state) {
                ("prepare", JobState::Done) => {
                    self.status_line = format!("analyzed {}", event.track_id);
                    for index in 0..2 {
                        if self.decks[index].track.as_ref().is_some_and(|track| track.id == event.track_id) {
                            self.refresh_analysis(index);
                            self.load_waveform(index, &event.track_id);
                        }
                    }
                }
                ("separate", JobState::Done) => {
                    for index in 0..2 {
                        if self.decks[index].track.as_ref().is_some_and(|track| track.id == event.track_id) {
                            let _ = self.load_tx.send(LoadRequest::Stems { index, track_id: event.track_id.clone() });
                        }
                    }
                }
                ("separate", JobState::Skipped) => {
                    self.status_line = format!("{}: no stems on this machine", event.track_id);
                }
                ("waveform", JobState::Done) => {
                    for index in 0..2 {
                        if self.decks[index].track.as_ref().is_some_and(|track| track.id == event.track_id) {
                            self.load_waveform(index, &event.track_id);
                        }
                    }
                }
                (_, JobState::Failed) => {
                    self.status_line = format!("{} failed: {}", event.kind, event.message.unwrap_or_default());
                }
                _ => {}
            }
        }
        self.seen_event_len = self.events.lock().expect("events poisoned").len();
    }

    fn load_waveform(&mut self, index: usize, track_id: &str) {
        let path = self
            .pipeline
            .lock()
            .expect("pipeline poisoned")
            .home
            .waveform_path(track_id);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(Some(waveform)) = waveform_from_json(&text) {
                self.decks[index].waveform = Some(waveform);
            }
        }
    }

    fn poll_load_results(&mut self) {
        while let Ok(result) = self.load_rx.try_recv() {
            match result {
                LoadResult::Track { index, track, buffer } => {
                    let deck_id = self.decks[index].engine_id.clone();
                    let sample_rate = self.engine.lock().expect("engine poisoned").sample_rate();
                    let loaded = self.engine.lock().expect("engine poisoned").deck_mut(&deck_id).map(|deck| {
                        deck.load(DeckLoaded {
                            track_id: track.id.clone(),
                            full_mix: Some(buffer.resample_to(sample_rate)),
                            stems: HashMap::new(),
                            grid: None,
                        })
                    });
                    self.decks[index].loading = false;
                    match loaded {
                        Some(Ok(())) => {
                            self.decks[index].track = Some(track.clone());
                            self.decks[index].stems_ready = false;
                            self.decks[index].waveform = None;
                            self.refresh_analysis(index);
                            self.status_line = format!("{} loaded: {}", self.decks[index].label, track.title);
                            // waveform + stems are anticipatory from here
                            let pipeline = Arc::clone(&self.pipeline);
                            let track_id = track.id.clone();
                            thread::spawn(move || {
                                let guard = pipeline.lock().expect("pipeline poisoned");
                                let _ = guard.queue_waveform(&track_id);
                            });
                        }
                        Some(Err(error)) => {
                            self.status_line = format!("load failed: {error}");
                        }
                        None => {
                            self.status_line = "load failed: deck missing".into();
                        }
                    }
                }
                LoadResult::Stems { index, stems } => {
                    let deck_id = self.decks[index].engine_id.clone();
                    let sample_rate = self.engine.lock().expect("engine poisoned").sample_rate();
                    let stems: HashMap<StemName, AudioBuffer> = stems
                        .into_iter()
                        .map(|(name, buffer)| (name, buffer.resample_to(sample_rate)))
                        .collect();
                    let result = self
                        .engine
                        .lock()
                        .expect("engine poisoned")
                        .deck_mut(&deck_id)
                        .map(|deck| deck.attach_stems(stems.clone()));
                    if matches!(result, Some(Ok(()))) {
                        self.decks[index].stems_ready = true;
                        self.status_line = format!("{} stems ready", self.decks[index].label);
                    }
                    let _ = stems;
                }
                LoadResult::Failed { request_label, error } => {
                    for deck in self.decks.iter_mut() {
                        deck.loading = false;
                    }
                    self.status_line = format!("{}: {error}", request_label);
                }
            }
        }
    }
}

fn waveform_from_json(text: &str) -> Result<Option<Waveform>, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let sample_rate = value.get("sampleRate").and_then(serde_json::Value::as_u64).unwrap_or(44_100) as u32;
    let seconds = value.get("secondsPerColumn").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
    let columns = value
        .get("peaks")
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let pair = row.as_array()?;
                    Some(openmix_audio::WaveformColumn {
                        min: pair.first()?.as_f64()? as f32,
                        max: pair.get(1)?.as_f64()? as f32,
                        rms: pair.get(2)?.as_f64().unwrap_or(0.0) as f32,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if columns.is_empty() {
        return Ok(None);
    }
    Ok(Some(Waveform { columns, sample_rate, seconds_per_column: seconds }))
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
        self.on_events();
        self.poll_load_results();
        while let Ok(tracks) = self.search_rx.try_recv() {
            self.search_note = format!("{} results", tracks.len());
            self.results = tracks;
        }

        egui::TopBottomPanel::top("search").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("OpenMix");
                ui.text_edit_singleline(&mut self.search_text);
                if ui.button("Search").clicked() {
                    self.run_search();
                }
                ui.label(&self.search_note);
            });
        });

        egui::TopBottomPanel::bottom("mixer").show(ctx, |ui| {
            self.mixer_panel(ui);
        });

        egui::SidePanel::right("library").default_width(360.0).show(ctx, |ui| {
            self.library_panel(ui);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let other = [1usize, 0];
            for index in 0..2 {
                if index == 1 {
                    ui.separator();
                }
                self.deck_panel(ui, index, other[index]);
            }
        });
    }
}

impl App {
    fn run_search(&mut self) {
        let text = self.search_text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let registry = Arc::clone(&self.registry);
        let tx = self.search_tx.clone();
        // A pasted URL is not a search: resolve it through the yt-dlp bridge
        // (when enabled) and show exactly that one track.
        if text.starts_with("http://") || text.starts_with("https://") {
            match self.ytdlp_bridge.clone() {
                Some(bridge) => {
                    thread::spawn(move || {
                        let tracks = match bridge.get_metadata(&text) {
                            Ok(track) => vec![track],
                            Err(error) => {
                                eprintln!("yt-dlp resolve failed: {}", error.message);
                                vec![]
                            }
                        };
                        let _ = tx.send(tracks);
                    });
                    self.search_note = format!("resolving URL via yt-dlp...");
                }
                None => {
                    self.search_note =
                        "a pasted URL needs the yt-dlp bridge: set OPENMIX_ALLOW_YTDLP=1 (see docs/LEGAL.md)".to_string();
                }
            }
            return;
        }
        let query = SearchQuery { text: text.clone(), limit: Some(40), offset: None };
        thread::spawn(move || {
            let merged = registry.search_all(&query, &openmix_sources::SearchAllOptions::default());
            let _ = tx.send(merged.tracks);
        });
        self.search_note = format!("searching \"{text}\"...");
    }

    fn load_into(&mut self, index: usize, track: TrackMetadata) {
        let _ = self.library.lock().expect("library poisoned").upsert_track(&track);
        self.decks[index].loading = true;
        self.status_line = format!("{} loading {}...", self.decks[index].label, track.title);
        let _ = self.load_tx.send(LoadRequest::Track { index, track });
    }

    fn deck_panel(&mut self, ui: &mut egui::Ui, index: usize, other: usize) {
        let label = self.decks[index].label;
        let engine_id = self.decks[index].engine_id.clone();
        ui.horizontal(|ui| {
            ui.heading(label);
            let track = &self.decks[index].track;
            if let Some(track) = track {
                ui.label(format!("{} — {}", track.artist, track.title));
                if self.decks[index].loading {
                    ui.spinner();
                }
                if let Some(analysis) = &self.decks[index].analysis {
                    ui.label(format!("{} BPM", analysis.bpm.round()));
                    ui.label(analysis.key_camelot.clone());
                }
                ui.label(format!("licence: {}", track.license.name));
            } else {
                ui.weak("no track");
            }
            if let Some(attribution) =
                self.decks[index].track.as_ref().and_then(|track| track.attribution.clone())
            {
                ui.colored_label(egui::Color32::GRAY, attribution);
            }
        });

        // transport state snapshot
        let (playing, position, duration, bpm_eff, pitch, keylock, has_stems, isolation) = {
            let guard = self.engine.lock().expect("engine poisoned");
            let deck = guard.deck(&engine_id);
            (
                deck.is_some_and(|deck| deck.is_playing()),
                deck.map(|deck| deck.position()).unwrap_or(0.0),
                deck.map(|deck| deck.duration()).unwrap_or(0.0),
                deck.and_then(|deck| deck.effective_bpm()),
                deck.map(|deck| deck.pitch_percent()).unwrap_or(0.0),
                deck.map(|deck| deck.keylock()).unwrap_or(true),
                deck.map(|deck| deck.has_stem_path()).unwrap_or(false),
                deck.and_then(|_| {
                    let _ = ();
                    None::<IsolationMode>
                }),
            )
        };
        let _ = (isolation, position);

        draw_waveform(ui, &self.decks[index], position, duration);

        ui.horizontal(|ui| {
            let engine = Arc::clone(&self.engine);
            let id = engine_id.clone();
            let play_label = if playing { "Pause" } else { "Play" };
            if ui.button(play_label).clicked() {
                let mut guard = engine.lock().expect("engine poisoned");
                if let Some(deck) = guard.deck_mut(&id) {
                    deck.toggle_play();
                }
            }
            if ui.button("Cue stop").clicked() {
                let mut guard = engine.lock().expect("engine poisoned");
                if let Some(deck) = guard.deck_mut(&id) {
                    deck.stop();
                }
            }
            // hot cue pads 1..8
            let cues: Vec<Option<f64>> = {
                let guard = engine.lock().expect("engine poisoned");
                guard.deck(&id).map(|deck| deck.hot_cues().to_vec()).unwrap_or_default()
            };
            for slot in 0..openmix_audio::HOT_CUE_SLOTS {
                let text = format!("C{}", slot + 1);
                let filled = cues.get(slot).copied().flatten().is_some();
                let button = ui.button(egui::RichText::new(text).color(if filled {
                    egui::Color32::from_rgb(120, 220, 120)
                } else {
                    egui::Color32::LIGHT_GRAY
                }));
                let engine = Arc::clone(&self.engine);
                let id2 = id.clone();
                if button.clicked() {
                    let mut guard = engine.lock().expect("engine poisoned");
                    if let Some(deck) = guard.deck_mut(&id2) {
                        let _ = deck.trigger_hot_cue(slot);
                    }
                }
                if button.secondary_clicked() {
                    let mut guard = engine.lock().expect("engine poisoned");
                    if let Some(deck) = guard.deck_mut(&id2) {
                        let _ = deck.clear_hot_cue(slot);
                    }
                }
            }
        });

        ui.horizontal(|ui| {
            let engine = Arc::clone(&self.engine);
            let id = engine_id.clone();
            ui.label("Loop");
            for beats in openmix_audio::LOOP_BEATS_OPTIONS {
                if ui.button(format!("{beats}")).clicked() {
                    let mut guard = engine.lock().expect("engine poisoned");
                    if let Some(deck) = guard.deck_mut(&id) {
                        let _ = deck.set_loop_beats(beats);
                    }
                }
            }
            if ui.button("Roll").clicked() {
                let mut guard = engine.lock().expect("engine poisoned");
                if let Some(deck) = guard.deck_mut(&id) {
                    deck.retrigger_loop();
                }
            }
            if ui.button("Exit").clicked() {
                let mut guard = engine.lock().expect("engine poisoned");
                if let Some(deck) = guard.deck_mut(&id) {
                    deck.exit_loop(true);
                }
            }
        });

        ui.horizontal(|ui| {
            // stem strip
            let engine = Arc::clone(&self.engine);
            let id = engine_id.clone();
            ui.group(|ui| {
                ui.add_enabled_ui(has_stems, |ui| {
                    ui.label("Stems");
                    for stem in [StemName::Vocals, StemName::Drums, StemName::Bass, StemName::Other] {
                        ui.horizontal(|ui| {
                            ui.label(stem.as_str());
                            let engine2 = Arc::clone(&engine);
                            let id2 = id.clone();
                            let stem_name = stem;
                            if ui.button("M").clicked() {
                                let mut guard = engine2.lock().expect("engine poisoned");
                                if let Some(deck) = guard.deck_mut(&id2) {
                                    let now = deck.is_stem_muted(stem_name);
                                    let _ = deck.set_stem_mute(stem_name, !now);
                                }
                            }
                            let engine2 = Arc::clone(&engine);
                            let id2 = id.clone();
                            if ui.button("S").clicked() {
                                let mut guard = engine2.lock().expect("engine poisoned");
                                if let Some(deck) = guard.deck_mut(&id2) {
                                    let _ = deck.toggle_stem_solo(stem_name);
                                }
                            }
                        });
                    }
                    let engine2 = Arc::clone(&engine);
                    let id2 = id.clone();
                    if ui.button("Acapella").clicked() {
                        let mut guard = engine2.lock().expect("engine poisoned");
                        if let Some(deck) = guard.deck_mut(&id2) {
                            let _ = deck.set_isolation(IsolationMode::Vocals);
                        }
                    }
                    let engine2 = Arc::clone(&engine);
                    let id2 = id.clone();
                    if ui.button("Instrumental").clicked() {
                        let mut guard = engine2.lock().expect("engine poisoned");
                        if let Some(deck) = guard.deck_mut(&id2) {
                            let _ = deck.set_isolation(IsolationMode::Instrumental);
                        }
                    }
                    let engine2 = Arc::clone(&engine);
                    let id2 = id.clone();
                    if ui.button("Full mix").clicked() {
                        let mut guard = engine2.lock().expect("engine poisoned");
                        if let Some(deck) = guard.deck_mut(&id2) {
                            let _ = deck.set_isolation(IsolationMode::Off);
                            deck.clear_stem_solos();
                        }
                    }
                });
            });

            ui.group(|ui| {
                ui.label("Pitch");
                let engine2 = Arc::clone(&engine);
                let id2 = id.clone();
                let mut value = pitch;
                if ui.add(egui::Slider::new(&mut value, -8.0..=8.0).text("%").show_value(true)).changed() {
                    let mut guard = engine2.lock().expect("engine poisoned");
                    if let Some(deck) = guard.deck_mut(&id2) {
                        deck.set_pitch_percent(value);
                    }
                }
                let engine2 = Arc::clone(&engine);
                let id2 = id.clone();
                let mut lock = keylock;
                if ui.checkbox(&mut lock, "Key lock").changed() {
                    let mut guard = engine2.lock().expect("engine poisoned");
                    if let Some(deck) = guard.deck_mut(&id2) {
                        deck.set_keylock(lock);
                    }
                }
                if let Some(bpm) = bpm_eff {
                    ui.label(format!("{:.2} eff", bpm));
                }
            });

            ui.group(|ui| {
                ui.label("EQ");
                for (band, name) in [
                    (EqBand::Low, "lo"),
                    (EqBand::Mid, "mid"),
                    (EqBand::High, "hi"),
                ] {
                    let engine2 = Arc::clone(&engine);
                    let id2 = id.clone();
                    let mut knob = 0.0f32;
                    if let Ok(guard) = self.engine.try_lock() {
                        if let Some(deck) = guard.deck(&id2) {
                            knob = deck.eq_knob(band);
                        }
                    }
                    ui.horizontal(|ui| {
                        ui.label(name);
                        if ui.add(egui::Slider::new(&mut knob, -1.0..=1.0).text("")).changed() {
                            let mut guard = engine2.lock().expect("engine poisoned");
                            if let Some(deck) = guard.deck_mut(&id2) {
                                deck.set_eq_knob(band, knob);
                            }
                        }
                    });
                }
                let engine2 = Arc::clone(&engine);
                let id2 = id.clone();
                if ui.button("Snap beat").clicked() {
                    let mut guard = engine2.lock().expect("engine poisoned");
                    if let Some(deck) = guard.deck_mut(&id2) {
                        deck.snap_to_beat();
                    }
                }
            });

            // sync + harmony
            let engine2 = Arc::clone(&engine);
            let follower = id.clone();
            let leader = self.decks[other].engine_id.clone();
            if ui.button("Sync").clicked() {
                let mut guard = engine2.lock().expect("engine poisoned");
                match guard.sync_deck(&follower, &leader, openmix_core::types::BeatQuantize::Beat) {
                    Ok(report) => self.status_line = format!("synced {follower}: {:+.2}%", report.pitch_percent),
                    Err(error) => self.status_line = format!("sync failed: {error}"),
                }
            }
            if let (Some(a), Some(b)) = (&self.decks[index].analysis, &self.decks[other].analysis) {
                let relation = camelot_relation(&a.key_camelot, &b.key_camelot);
                ui.colored_label(relation.1, relation.0);
            }
        });
    }

    fn mixer_panel(&mut self, ui: &mut egui::Ui) {
        let engine = Arc::clone(&self.engine);
        ui.horizontal(|ui| {
            let mut x = self.crossfader;
            if ui.add(egui::Slider::new(&mut x, 0.0..=1.0).text("crossfader")).changed() {
                self.crossfader = x;
                engine.lock().expect("engine poisoned").set_crossfader(x);
            }
            egui::ComboBox::from_id_salt("curve")
                .selected_text(format!("{:?}", self.curve))
                .show_ui(ui, |ui| {
                    for curve in [CrossfaderCurve::ConstantPower, CrossfaderCurve::Linear, CrossfaderCurve::SharpestCut] {
                        let engine3 = Arc::clone(&engine);
                        if ui.selectable_value(&mut self.curve, curve, format!("{curve:?}")).clicked() {
                            engine3.lock().expect("engine poisoned").set_crossfader_curve(curve);
                        }
                    }
                });
            let mut db = self.master_db;
            if ui.add(egui::Slider::new(&mut db, -40.0..=6.0).text("master dB")).changed() {
                self.master_db = db;
                engine.lock().expect("engine poisoned").set_master_gain_db(db);
            }

            // meters
            let (peak_a, peak_b, master_peak, reduction) = {
                let guard = engine.lock().expect("engine poisoned");
                (
                    guard.deck("deck-1").map(|deck| deck.last_peak()).unwrap_or(0.0),
                    guard.deck("deck-2").map(|deck| deck.last_peak()).unwrap_or(0.0),
                    guard.master_peak(),
                    guard.limiter_reduction_db(),
                )
            };
            meter(ui, "A", peak_a);
            meter(ui, "B", peak_b);
            meter(ui, "master", master_peak);
            ui.label(format!("lim {reduction:.1} dB"));
        });
        ui.label(&self.status_line);
    }

    fn library_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Search results");
        ui.label("click A or B to load a deck");
        egui::ScrollArea::vertical().show(ui, |ui| {
            for track in self.results.clone() {
                ui.horizontal(|ui| {
                    ui.label(track.title.clone());
                    ui.weak(track.artist.clone());
                    if let Some(bpm) = track.bpm_hint {
                        ui.label(format!("{bpm:.0}"));
                    }
                    ui.label(track.license.name.clone());
                    if ui.button("A").clicked() {
                        self.load_into(0, track.clone());
                    }
                    if ui.button("B").clicked() {
                        self.load_into(1, track.clone());
                    }
                });
            }
        });
        ui.separator();
        ui.heading("Local folder");
        ui.label("crates + MIDI mapping are planned in v1.1 (schema ready)");
    }
}

fn camelot_relation(a: &str, b: &str) -> (String, egui::Color32) {
    if parse_camelot(a).is_err() || parse_camelot(b).is_err() {
        return ("key?".into(), egui::Color32::GRAY);
    }
    let compatibility = harmonic_compatibility(a, b);
    let color = if compatibility.compatible {
        egui::Color32::from_rgb(120, 220, 120)
    } else {
        egui::Color32::from_rgb(230, 120, 120)
    };
    let text = match compatibility.relation {
        openmix_core::keys::HarmonicRelation::Same => "same key".to_string(),
        openmix_core::keys::HarmonicRelation::Relative => "relative".to_string(),
        openmix_core::keys::HarmonicRelation::Adjacent => "adjacent".to_string(),
        openmix_core::keys::HarmonicRelation::EnergyBoost => "+7 boost".to_string(),
        openmix_core::keys::HarmonicRelation::None => format!(
            "{} vs {} (clash)",
            format_camelot(parse_camelot(a).unwrap()),
            format_camelot(parse_camelot(b).unwrap())
        ),
    };
    (text, color)
}

fn meter(ui: &mut egui::Ui, label: &str, peak: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(80.0, 12.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, egui::Color32::from_gray(40));
    let width = rect.width() * (peak.clamp(0.0, 1.0));
    let fill = egui::Rect::from_min_size(rect.min, egui::vec2(width, rect.height()));
    let color = if peak > 0.98 {
        egui::Color32::from_rgb(240, 80, 80)
    } else {
        egui::Color32::from_rgb(110, 220, 110)
    };
    painter.rect_filled(fill, 2.0, color);
    ui.label(label);
}

fn draw_waveform(ui: &mut egui::Ui, slot: &DeckSlot, position: f64, duration: f64) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 90.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, egui::Color32::from_gray(24));
    let seconds = if duration > 0.0 {
        duration
    } else {
        slot.waveform.as_ref().map(|wave| wave.duration()).unwrap_or(1.0)
    };
    if let Some(waveform) = &slot.waveform {
        let mid = rect.center().y;
        let column_width = rect.width() / waveform.columns.len().max(1) as f32;
        let scale = mid / 1.0f32;
        for (index, column) in waveform.columns.iter().enumerate() {
            let x = rect.min.x + index as f32 * column_width;
            let top = mid - column.max.max(0.0) * scale;
            let bottom = mid - column.min.min(0.0) * scale;
            let energy = ((column.rms * 4.0).clamp(0.1, 1.0) * 255.0) as u8;
            painter.rect_filled(
                egui::Rect::from_min_max(egui::pos2(x, top), egui::pos2(x + column_width * 0.9, bottom)),
                0.0,
                egui::Color32::from_rgb(energy / 3, energy, 255 - energy / 2),
            );
        }
    }
    // beat grid overlay (120 BPM anchor 0 fallback = none)
    if let Some(grid) = slot.analysis.as_ref().map(|row| BeatGrid {
        anchor_sec: row.beat_anchor_sec,
        bpm: row.bpm,
        beats_per_bar: row.beats_per_bar,
        confidence: None,
    }) {
        let period = 60.0 / grid.bpm;
        let first = ((0.0f64).max(grid.anchor_sec) - grid.anchor_sec) / period;
        let mut beats = first.floor() as i64;
        loop {
            let t = grid.anchor_sec + beats as f64 * period;
            if t > seconds {
                break;
            }
            if t >= 0.0 {
                let x = rect.min.x + (t / seconds.max(1e-6)) as f32 * rect.width();
                let strong = (beats.rem_euclid(grid.beats_per_bar as i64)) == 0;
                painter.vline(
                    x,
                    rect.y_range(),
                    egui::Stroke::new(
                        if strong { 1.2f32 } else { 0.5f32 },
                        if strong {
                            egui::Color32::from_white_alpha(140)
                        } else {
                            egui::Color32::from_white_alpha(50)
                        },
                    ),
                );
            }
            beats += 1;
        }
    }
    // playhead
    if seconds > 0.0 {
        let x = rect.min.x + (position / seconds) as f32 * rect.width();
        painter.vline(x, rect.y_range(), egui::Stroke::new(2.0f32, egui::Color32::YELLOW));
    }
}

# OpenMix Architecture

OpenMix is an open-source DJ player/mixer: two or more decks, crossfader, 3-band
EQ, hot cues, loops, beat sync, harmonic (Camelot) mixing, and **AI stem
separation with live vocal isolate**. Music comes from pluggable sources; the
whole app runs locally on the user's machine.

Read `docs/LEGAL.md` before shipping or advertising this tool: it maps every
source and every AI model to its terms-of-service and licence status.

## 1. Process model

**Rust rewrite (2026-12-31): the app is one native process, not Electron.**
The user brief was updated from "Electron + Web Audio" to "Rust, not Electron",
so `apps/openmix-app` is an egui/eframe application, the audio engine is the
`openmix-audio` crate (cpal + hand-rolled mixer), and the former TypeScript
packages were ported 1:1 (`core → openmix-core`, `sources → openmix-sources`,
`analysis-worker → openmix-worker`). The Python ML worker is the only sidecar —
demucs/torch are a Python ecosystem, and keeping them out-of-process means the
app degrades to "no stems" when absent instead of failing to start.

```mermaid
flowchart LR
  subgraph App["openmix-app (one native Rust process)"]
    UI["egui UI<br/>decks, waveforms, mixer"]
    AE["openmix-audio<br/>cpal callback: decks -> EQ -> xfade -> limiter"]
    SRC["openmix-sources<br/>TrackSource adapters + registry"]
    LIB["openmix-library<br/>rusqlite (bundled SQLite)"]
    PIPE["openmix-pipeline<br/>resumable job queue + cache"]
    UI --> AE
    PIPE --> SRC
    PIPE --> LIB
  end

  subgraph Worker["Python analysis worker (localhost HTTP, optional)"]
    AN["Analysis: BPM / key / beats (numpy)"]
    ST["Separation: demucs stems + vocal isolate"]
  end

  PIPE -->|"POST /analyze"| AN
  PIPE -->|"POST /separate"| ST
```

Why this shape:

- **One audio thread, zero IPC.** The cpal callback renders the same graph the
  unit tests render offline (`AudioEngine::process_block`), so what is tested is
  what plays. Web Audio's `preservesPitch` is replaced by the crate's own WSOLA
  time-stretcher, which is unit-tested on real samples (key measured before and
  after tempo change).
- **Background threads instead of processes.** Loader (network + ffmpeg decode)
  and pipeline (queue draining) run on their own threads talking to the UI over
  `std::sync::mpsc`; the engine/library sit behind `Arc<Mutex<…>>` because all
  UI operations are quick field writes, not blocking IO.
- **Python worker owns ML inference only.** Same localhost HTTP contract as
  before (unchanged, see §3) — the Rust `openmix-worker` client mirrors it.

The Electron/Web Audio design lives in git history (commits `7747de4`–`e2a0fcb`,
including the abandoned `packages/audio-engine` TS port).

### 1.1 Audio delivery (simplified by the rewrite)

The Electron build needed a custom `openmix-audio://` protocol because a
hardened renderer cannot read `file://` and Node `fetch` rejects it. A native
Rust process reads files directly: `openmix-audio::decode` shells out to the
user's `ffmpeg` for any container (mp3/aac/ogg/flac/wav — same binary the
worker and loudnorm step already use) and hands the `AudioBuffer` to the deck.
Provider URLs (`https://…` previews) are fetched by the loader thread into the
disk cache first, so seeking never waits on the network. `StreamHandle::expires_at`
(signed Deezer URLs) is still honoured: a stale cached URL re-resolves.

## 2. Repository layout

```
openmix/
  Cargo.toml                 Rust workspace (6 library crates + the app)
  crates/
    openmix-core/            domain types + pure DJ math: keys, beat grid, sync (no IO)
    openmix-sources/         TrackSource adapters (local/Deezer/Jamendo/Archive/SoundCloud/yt-dlp) + registry
    openmix-worker/          typed HTTP client for the Python side
    openmix-audio/           decks, stem channels, EQ, crossfader, WSOLA, limiter, cpal
    openmix-library/         rusqlite schema, analyses, cues, crates, history, cache quota
    openmix-pipeline/        resumable job queue: fetch -> loudnorm -> analyze -> separate
  services/
    python-worker/           FastAPI + numpy baseline + demucs backend (lazy) [done]
  apps/
    openmix-app/             egui desktop UI driving everything above (the only binary)
  docs/                      ARCHITECTURE.md · LEGAL.md · ROADMAP.md
```

Test commands: `cargo test` (offline; some tests use local ffmpeg/ffprobe),
`python -m pytest` inside `services/python-worker`, and
`.venv/Scripts/python bench_stems.py` there for the GPU stem benchmark. The
TypeScript workspace and its `live/` tests were retired with the Rust port —
they remain in git history.

Dependency direction is one-way: `app -> pipeline|audio|library|sources -> core`,
`core -> nothing`. `openmix-core` has zero runtime dependencies beyond serde,
which is what keeps the DJ math (beat grid, Camelot, sync) unit-testable in
milliseconds — the same property the TS `core` package had.

## 3. Analysis worker contract (step 3, baseline implemented)

`services/python-worker` is a FastAPI app bound to **127.0.0.1 only** (`__main__.py`
refuses any other host) and is spawned by `openmix-app` on port 8765 when the
project venv exists. It is stateless per request: a crash cannot corrupt the
library, and the app stays usable without it.

| Endpoint | Behaviour |
| --- | --- |
| `GET /healthz` | `{status, version, analysisVersion}` — the spawn-readiness probe |
| `GET /capabilities` | `{ffmpeg, ffprobe, numpy, torch, demucs, device, stems, realtime, reasons}` |
| `POST /analyze` | `{path, sampleRate?, maxDurationSec?}` → bpm, anchor, beatsPerBar, confidence, beatTimes, key (`organic`/`camelot`/strength/alternatives), embedded capabilities |
| `POST /separate` | `{path, outDir, model?, vocalOnly?}` → stem paths, or **503** with the reason |

Baseline analysis needs **no** heavy dependency: audio is decoded through the
`ffmpeg` binary (`audio.py`), and `spectral.py` + `tempo.py` + `key.py` do STFT,
onset flux, tempo and chroma in pure numpy. Chosen deliberately — Essentia is AGPL
and aubio is GPL, so keeping the default path numpy-only leaves the licence
decision open (docs/LEGAL.md §3).

Tempo method and its honest limits: FFT autocorrelation of the onset envelope over
60–200 BPM, **parabolic interpolation** of the peak (120 BPM at hop 512/22.05 kHz
is lag 21.53, and integer lags alone gave 117.5 BPM), then a **least-squares line
fit** through (beat index, sub-frame peak position) — which is exactly the
`BeatGrid = anchorSec + n * 60/bpm` model, so the grid cannot drift over a long
track. Frame times use the window **centre**, not the start (the start biased every
beat 46 ms early). Octave ties are broken by a log-normal prior at 120 BPM
(`tempo_prior`), because on perfectly even material the autocorrelation genuinely
prefers the sub-harmonic (measured: ac[43]=0.861 vs ac[21]=0.679 for a 120 BPM
click track). Consequence to know about: material far above the prior (174 BPM
drum and bass) may report its half tempo, which is also how DJs label it.

Verified numbers on synthetic 8 s click tracks (`tests/test_analysis.py`): target
90 → 90.01, 120 → 120.05, 128 → 128.00, 150 → 149.99, with constant beat phase
(no drift). The 30 s Deezer preview is enough for tempo but short for key
confidence — the UI should show `key.strength` rather than a bare letter.

The stem tier is the part still gated: `stems.py` imports `demucs`/`torch` lazily
and `/capabilities` reports exactly what is importable, so `POST /separate` answers
503 (`stem separation unavailable: …`) and the pipeline marks the job `skipped`
while playback continues. Enabling it means installing `demucs` + `torchaudio`
(see the approval note in docs/ROADMAP.md).

## 4. TrackSource layer (implemented)

One trait, any provider (`openmix-core::types::TrackSource`):

```ts
interface TrackSource {
  readonly id: string;
  readonly displayName: string;
  readonly capabilities: SourceCapabilities;
  search(query: SearchQuery, signal?: AbortSignal): Promise<SearchResult>;
  getMetadata(sourceTrackId: string, signal?: AbortSignal): Promise<TrackMetadata>;
  getStreamUrl(sourceTrackId: string, signal?: AbortSignal): Promise<StreamHandle>;
}
```

Rules the whole app relies on:

- **Global track ids** are `"{source}:{source_track_id}"` (`make_track_id` /
  `parse_track_id`). Only the first colon splits, so Windows paths
  (`local:C:\...`) survive. Every table, cache key and queue row stores the
  global id; cache file names go through `slugify`.
- **`capabilities` are honest.** A preview-only source sets `previews_only` and
  `is_preview`; the UI must show a "30s preview" badge and must not offer it as
  a full deck track.
- **`license` travels with the track.** `allows_remix` is the flag that decides
  whether publishing an extracted acapella is permitted; it is surfaced in the UI.
- **Signed URLs expire.** `StreamHandle::expires_at` lets the pipeline re-resolve
  instead of caching a dead URL (Deezer previews do expire — `parse_signed_expiry`
  reads the `hdnea=...exp=` claim, live-verified 2026-12-31).
- **Providers are IO-injected.** the JSON transport (`JsonFetcher`) and the
  yt-dlp runner (`CommandRunner`) are traits, so unit tests never hit the
  network and never spawn a binary.

Implemented adapters:

| Source            | Tier        | Full length | Notes |
| ----------------- | ----------- | ----------- | ----- |
| `LocalFolderSource` | clean     | yes         | The user's own files; the only mainstream-catalogue path we ship |
| `JamendoSource`   | clean       | yes         | Creative Commons, requires `client_id`, attribution mandatory |
| `InternetArchiveSource` | clean | yes       | Public Solr search + metadata APIs, no key; per-item licence parsed from `licenseurl`, unknown items keep remix off |
| `DeezerSource`    | clean       | 30s preview | Metadata + preview for digging/crate building |
| `SoundCloudSource` | clean, opt-in | yes       | Official v2 API; needs a legacy `SOUNDCLOUD_CLIENT_ID` (new app signups closed 2023); non-streamable tracks filtered |
| `YtdlpSource`     | grey, opt-in | yes (URL)  | Disabled unless `enabled: true` **and** `OPENMIX_ALLOW_YTDLP=1`; no catalog search |
| `SpotifySource` (`openmix-spotify`) | grey, opt-in | yes | Disabled unless `enabled: true` **and** `OPENMIX_ALLOW_SPOTIFY=1` **and** `SPOTIFY_CLIENT_ID`; OAuth PKCE login, Web API search, librespot-audio decrypts the played track to `~/.openmix/spotify/*.ogg`, decks treat it as a local file |
| Spotify via browser-cookie theft / spotdl | **not implemented** | — | See `docs/LEGAL.md` — the gated adapter uses a real login, not stolen sessions |
| Bandcamp | **not implemented** | — | No public API; search JSON is behind a JS client challenge (verified live 2026-12-31) |

`SourceRegistry::search_all` fans out to every searchable source in priority
order (local → jamendo → archive → deezer → soundcloud → grey), never lets one
provider break the search (per-source errors are reported in `failures`, slow
sources hit the per-source timeout), and de-duplicates by ISRC keeping the
cleaner source.

## 5. Processing pipeline (implemented, `openmix-pipeline`)

State machine per track, driven by a queue and persisted in SQLite so a crash
resumes instead of restarting:

```mermaid
stateDiagram-v2
  [*] --> queued
  queued --> fetching: getStreamUrl + download
  fetching --> normalizing: ffmpeg loudnorm EBU R128
  normalizing --> analyzing: BPM / key / beats / waveform peaks
  analyzing --> separating: 4 stems + vocal isolate
  separating --> ready
  analyzing --> ready: no GPU and no CPU budget -> stems skipped
  fetching --> failed
  normalizing --> failed
  analyzing --> failed
  separating --> ready: separation error never blocks playback
  ready --> [*]
```

Cache layout (all keys are global track ids, so two providers never collide):

```
~/.openmix/
  library.db                  SQLite: tracks, analyses, stems, cues, crates, plays, jobs
  audio/<trackid>/source.m4a  raw fetched stream (optional, honouring license.allowsDownload)
  audio/<trackid>/normalised.wav
  stems/<trackid>/vocals.wav
  stems/<trackid>/drums.wav
  stems/<trackid>/bass.wav
  stems/<trackid>/other.wav
  waveforms/<trackid>.json    peaks + min/max per pixel column, beat grid
  models/                     Demucs / Stem Fission checkpoints
```

Three stem layers, automatic fallback (the product requirement):

1. **Offline** — full separation at import time, highest quality, written to
   `stems/<trackid>/*.wav`.
2. **Anticipatory** — the moment a track is loaded onto the *next* deck, a
   background separation job starts (highest queue priority). By the time the
   track is audible its stems usually exist, which is what makes "real-time"
   mostly irrelevant in practice.
3. **Real-time** — a small streaming model over 1–2 s chunks with overlap when no
   stems exist yet. Perceived latency target < 200 ms, with up to 1–3 s of
   lookahead allowed.

Graceful degradation, in order: CUDA GPU → full model; CPU only → distilled small
model, lower quality, may run only for the vocal stem; nothing usable →
`getStems()` returns `null`, the stem strip renders disabled with an explanation,
and playback of the full mix continues. Playback never waits on analysis.

Stem access from the UI is two calls (implemented): the library stores the set
(`stem_sets`/`stems` rows) and the app decodes the files into `AudioBuffer`s,
then `Deck::attach_stems` swaps the deck into stem mode at the exact playhead:

```rust
// openmix-pipeline
fn prefetch_stems(&self, track_id: &str) -> Result<i64, rusqlite::Error>; // anticipatory, priority 5
// openmix-library
fn stem_set(&self, track_id: &str) -> Result<Option<(i64, String, Vec<(String, String, f64)>)>, rusqlite::Error>;
// openmix-audio
fn attach_stems(&mut self, stems: HashMap<StemName, AudioBuffer>) -> Result<(), String>;
```

No `getStems() -> null` ambiguity: an absent stem set is simply no row, the
deck keeps its full-mix channel, and the UI renders the strip disabled with the
skip reason recorded on the job.

## 6. Audio engine (`openmix-audio`, implemented)

Per deck, four stem sources + full mix, all feeding the deck's channel strip —
the same graph the Electron design specified, now as plain Rust:

```mermaid
flowchart LR
  SV["stem: vocals"] --> GV[gain] --> SUM[sum]
  SD["stem: drums"] --> GD[gain] --> SUM
  SB["stem: bass"] --> GB[gain] --> SUM
  SO["stem: other"] --> GO[gain] --> SUM
  SUM --> EQ["low-shelf -> peaking -> high-shelf (RBJ biquads)"] --> FADER["fader x mute"] --> XF["crossfader curve"]
  XF --> LIM["master soft limiter"] --> CLIP["tanh soft-clip"] --> OUT["master gain -> cpal"]
  SUM -. "pre-fader cue tap" .-> MON["monitor bus"]
```

- Each stem is read from one `AudioBuffer` per channel; mute/solo/isolation are
  per-block gain ramps, never a seek — the acapella/instrumental toggle lands
  within one render quantum.
- EQ: three cascaded biquads (120 Hz shelf, 1 kHz peaking Q0.7, 4.5 kHz shelf);
  knob law maps [-1,1] -> [-60,+6] dB so the kill position is a true kill.
- Tempo/key: `rate = 1 + pitch/100`, clamped to +/- 8 %. Key-lock ON runs the
  stream through **WSOLA** (`stretch.rs`) — tempo follows, pitch measured
  constant in the tests; key-lock OFF is a linear resample (vinyl: pitch
  follows tempo). This replaces SoundTouchJS/AudioWorklet from the Electron
  plan: the stretcher is our own code, unit-tested on synthetic tones and
  click tracks.
- Loops are grid-quantised (`set_loop_beats(1|2|4|8|16)`), wrap in the read
  path with stream resets, roll via `retrigger_loop`, exit resumes at the loop
  end like Rekordbox. 8 hot cue slots, quantised on set.
- Master: soft-knee limiter (threshold -1 dBFS, knee 6 dB, ratio 12, attack
  3 ms, release 150 ms) then a tanh soft-clip curve so hot mixes breathe
  instead of clipping; `master_peak()` and `limiter_reduction_db()` feed the
  UI meters.
- Beat sync uses `openmix-core` maths: `compute_tempo_sync` sets the follower
  pitch fader, `compute_phase_offset` then nudges its position — `sync_deck()`
  returns a `SyncReport` the UI shows. `tests/mixer.rs` locks it to rendered
  audio: a 120 BPM follower matches a 128 BPM leader (+6.67 %) and the beat
  phases stay aligned across 2 s of real output.

## 7. Data model (implemented, `openmix-library`)

The v1 migration ships this schema (slight growth from the original draft:
`progress`/`payload` on jobs, `key_strength`/`alternatives` on analyses):

```
tracks(id PK, source, source_track_id, title, artist, album, duration_sec,
       artwork_url, isrc, license_kind, license_name, license_url,
       allows_remix, is_preview, source_url, attribution, added_at)
analyses(track_id FK, bpm, key_camelot, key_organic, key_strength, beat_anchor_sec,
         beats_per_bar, confidence, analyzed_at, analyzer_version, alternatives)
stem_sets(id PK, track_id FK, model, sample_rate, created_at, ready)
stems(stem_set_id FK, name, path, gain_db)
cues(track_id FK, kind['hot'|'saved'], idx, label, position_sec, length_sec, color)
waveforms(track_id FK, path, columns, created_at, accessed_at, bytes)
crates(id PK, name UNIQUE, position, created_at)
crate_tracks(crate_id, track_id, position, added_at)
play_history(id PK, track_id, deck, started_at, ended_at, mixed_in_track_id)
jobs(id PK, track_id, kind, state, priority, attempts, last_error, payload, progress, updated_at)
schema_meta(version, applied_at)
```

`jobs` doubles as the queue. The brief named BullMQ; it needs Redis, a real
install burden for a desktop app, so `openmix-pipeline` implements the planned
`QueuePort` trait with the SQLite driver as default (idempotent enqueue,
stale-`running` crash recovery, priority order) — a Redis-backed driver can be
added behind the same trait later. Flagged in `docs/ROADMAP.md` as a deviation.
`rusqlite` bundles SQLite, so no system database is required; two connections
(library + queue) share the file under WAL mode.

## 8. Reference implementations studied

- **Mixxx** (GPL, C++/Qt) — `src/` engine, beat grid and cue semantics. Behaviour
  reference only; no code is copied, and its GPL code must not be linked into
  this MIT/Apache-licensed tree.
- **Rekordbox / Serato / VirtualDJ** — UX and feature-set references only
  (closed source; no reverse-engineering of their formats or assets).
- **Essentia / librosa / aubio / madmom** — analysis backends (licence caveats in
  `docs/LEGAL.md`: Essentia is AGPL, aubio is GPL — both matter for distribution).
- **Demucs / Stem Fission / UVR models** — separation backends; the model weights
  carry their own licences, and the vocal-focused models are preferred for isolate.

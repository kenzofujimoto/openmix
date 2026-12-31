# OpenMix Architecture

OpenMix is an open-source DJ player/mixer: two or more decks, crossfader, 3-band
EQ, hot cues, loops, beat sync, harmonic (Camelot) mixing, and **AI stem
separation with live vocal isolate**. Music comes from pluggable sources; the
whole app runs locally on the user's machine.

Read `docs/LEGAL.md` before shipping or advertising this tool: it maps every
source and every AI model to its terms-of-service and licence status.

## 1. Process model

Three processes, one responsibility each. Audio never crosses a process boundary
except through files or localhost HTTP.

```mermaid
flowchart LR
  subgraph Renderer["Renderer (Chromium, React)"]
    UI["Decks, waveforms, mixer"]
    AE["AudioEngine<br/>Web Audio graph"]
    UI --> AE
  end

  subgraph Main["Electron main (Node)"]
    SRC["SourceRegistry<br/>TrackSource adapters"]
    LIB["LibraryStore<br/>better-sqlite3"]
    PIPE["Pipeline<br/>job queue + cache"]
    IPC["IPC layer<br/>typed channels"]
    PIPE --> SRC
    PIPE --> LIB
    IPC --> SRC
    IPC --> LIB
    IPC --> PIPE
  end

  subgraph Worker["Python analysis worker (localhost HTTP)"]
    AN["Analysis<br/>BPM / key / beats"]
    ST["Separation<br/>stems + vocal isolate"]
  end

  AE -->|"load /seek/sync commands"| IPC
  IPC -->|"stream + stem paths"| AE
  PIPE --> AN
  PIPE --> ST
  Renderer <--"IPC (contextBridge)"--> Main
```

Why this split:

- **Renderer owns the audio graph.** Web Audio is sample-accurate and lives where
  the `AudioContext` is. Doing mixing in the main process would mean shipping a
  second audio engine (and losing `AudioWorklet`).
- **Main owns everything privileged**: network to music providers (CORS-free),
  SQLite, the filesystem cache, spawning `ffmpeg` and the Python worker. The
  renderer reaches it only through typed IPC with a `contextBridge` preload —
  `nodeIntegration: false`, `contextIsolation: true`.
- **Python worker owns ML inference.** Demucs/Stem Fission/onnxruntime are a
  Python ecosystem. Keeping it behind localhost HTTP means the app degrades to
  "no stems" when the worker is absent instead of failing to start.

Tauri was rejected for v1: OpenMix needs Node subprocess management, `better-sqlite3`,
and BullMQ-style queueing in the app shell, and Electron gives that without a Rust sidecar.
Tauri stays a documented later option (the `TrackSource`, `Pipeline` and `AudioEngine`
packages are framework-free and would move unchanged).

### 1.1 Audio delivery to the renderer (verified constraint)

`file://` URLs are **not** readable by the audio graph: Node's `fetch` rejects them
("not implemented") and a hardened Electron renderer (`contextIsolation`, no
`webSecurity` escape hatch) blocks them too. So the main process exposes one scheme
for all playback:

```
openmix-audio://<trackId>?kind=source|stem:<name>|normalised
```

handled by `protocol.handle('openmix-audio', …)` in the main process, which resolves
the track id through `SourceRegistry`/cache, streams **with byte-range support**
(seek and loop-roll need partial reads), validates the id against the library
(never a raw path from the renderer), and applies `StreamHandle.expiresAt` to
re-resolve stale provider URLs. `getStreamUrl()` therefore returns a *provider*
URL (`https:` or `file:`) that only the main process consumes; the renderer always
gets an `openmix-audio://` URL. Stem WAVs are served from disk the same way, which
is what makes per-stem `GainNode` mixing possible without shipping PCM through IPC.

## 2. Repository layout

```
openmix/
  package.json               npm workspaces root (test, typecheck)
  tsconfig.json              one strict TS config for all packages
  vitest.config.ts           test + coverage thresholds (90% lib / 80% comp)
  docs/
    ARCHITECTURE.md          this file
    LEGAL.md                 ToS / licence matrix, grey-zone boundaries
    ROADMAP.md               step-by-step delivery status
  packages/
    core/                    @openmix/core      domain types + pure DJ math (no IO)
    sources/                 @openmix/sources   TrackSource adapters + registry
    analysis-worker/         @openmix/analysis-worker  HTTP client for the Python side [done]
    library/                 @openmix/library    SQLite schema, crates, play history  [planned]
    pipeline/                @openmix/pipeline   job queue: fetch -> normalize -> analyze -> stems [planned]
    audio-engine/            @openmix/audio-engine  decks, stems, EQ, sync, limiter   [planned]
  services/
    python-worker/           FastAPI + numpy baseline + demucs backend (lazy) [baseline done]
  apps/
    desktop/                 Electron shell + React UI (decks, library, mixer) [planned]
  live/                      live tests: real Deezer, real ffmpeg, spawned Python worker
```

Run them separately: `npm test` (offline, only local ffmpeg/ffprobe), `npm run test:live`
(network + spawned Python worker), `python -m pytest` inside `services/python-worker`.

Dependency direction is one-way: `apps -> packages/*`, `sources|pipeline -> core`,
`core -> nothing`. `core` has zero runtime dependencies, which is what makes the
DJ math (beat grid, Camelot, sync) unit-testable in milliseconds.

## 3. Analysis worker contract (step 3, baseline implemented)

`services/python-worker` is a FastAPI app bound to **127.0.0.1 only** (`__main__.py`
refuses any other host) and is spawned by the Electron main process on a free port.
It is stateless per request: a crash cannot corrupt the library, and the app stays
usable without it.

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

One interface, any provider (`packages/core/src/types.ts`):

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

- **Global track ids** are `"<source>:<sourceTrackId>"` (`makeTrackId` /
  `parseTrackId`). Only the first colon splits, so Windows paths (`local:C:\...`)
  survive. Every table, cache key and IPC message stores the global id.
- **`capabilities` are honest.** A preview-only source sets `previewsOnly: true`
  and `TrackMetadata.isPreview: true`; the UI must show a "30s preview" badge and
  must not offer it as a full deck track.
- **`license` travels with the track.** `allowsRemix` is the flag that decides
  whether publishing an extracted acapella is permitted; it is surfaced in the UI.
- **Signed URLs expire.** `StreamHandle.expiresAt` lets the pipeline re-resolve
  instead of caching a dead URL (Deezer previews do expire — `parseSignedExpiry`
  reads the `hdnea=...exp=` claim).
- **Providers are IO-injected.** `fetch`, `sleep`, and the yt-dlp runner come from
  options, so tests never hit the network and never spawn a binary.

Implemented adapters:

| Source            | Tier        | Full length | Notes |
| ----------------- | ----------- | ----------- | ----- |
| `LocalFolderSource` | clean     | yes         | The user's own files; the only mainstream-catalogue path we ship |
| `JamendoSource`   | clean       | yes         | Creative Commons, requires `client_id`, attribution mandatory |
| `DeezerSource`    | clean       | 30s preview | Metadata + preview for digging/crate building |
| `YtdlpSource`     | grey, opt-in | yes (URL)  | Disabled unless `enabled: true` **and** `OPENMIX_ALLOW_YTDLP=1`; no catalog search |
| Spotify via cookies / librespot / spotdl | **not implemented** | — | See `docs/LEGAL.md` |

`SourceRegistry.searchAll` fans out to every searchable source in priority order
(local → jamendo → deezer → grey), never lets one provider break the search
(per-source errors are reported in `failures`), de-duplicates by ISRC keeping the
cleaner source, and supports caller aborts plus a per-source timeout.

## 5. Processing pipeline (planned, step 3 remainder)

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

Internal stem API (implemented in step 4):

```ts
getStems(trackId: string, mode: 'offline' | 'realtime' | 'preview'): Promise<StemSet | null>
// StemSet = { vocals: stem, drums: stem, bass: stem, other: stem }  (4 × 48 kHz)
```

## 6. Audio engine (planned, step 4)

Per deck, four stem sources + full mix, all feeding the deck's channel strip:

```mermaid
flowchart LR
  SV["stem: vocals"] --> GV[Gain] --> EQV["EQ high/mid/low"] --> GC[Deck gain]
  SD["stem: drums"]   --> GD[Gain] --> EQD[EQ] --> GC
  SB["stem: bass"]    --> GB[Gain] --> EQB[EQ] --> GC
  SO["stem: other"]   --> GO[Gain] --> EQO[EQ] --> GC
  GC --> XF["crossfader curve"] --> LIM["master soft limiter"] --> OUT[AudioContext.destination]
```

- Each stem is its own `AudioBufferSourceNode` + `GainNode`, started with an
  identical `time`/`offset`, so mute/solo is a gain ramp and never a seek.
- EQ: three cascaded `BiquadFilterNode`s (low-shelf, peaking, high-shelf).
- Tempo/key: `playbackRate` with key-lock needs real time-stretch —
  SoundTouchJS in an `AudioWorklet` (RubberBand wasm is the evaluated alternative).
  Pitch fader ±8 % by default.
- Master: `DynamicsCompressorNode` as a soft limiter plus a look-ahead gain trim
  to keep the sum from clipping.
- Beat sync uses `@openmix/core` math (`computeTempoSync`, `computePhaseOffset`)
  for the numbers, then applies them by setting `playbackRate` and nudging the
  deck position so the beats align at the next bar boundary.

## 7. Data model draft (step 7)

```
tracks(id PK, source, source_track_id, title, artist, album, duration_sec,
       artwork_url, isrc, license_kind, license_name, license_url,
       allows_remix, is_preview, source_url, attribution, added_at)
analyses(track_id FK, bpm, key_camelot, key_organic, beat_anchor_sec,
         beats_per_bar, confidence, analyzed_at, analyzer_version)
stem_sets(track_id FK, model, sample_rate, created_at, ready)
stems(stem_set_id FK, name, path, gain_db)
cues(track_id FK, kind['hot'|'saved'], index, label, position_sec, length_sec, color)
waveforms(track_id FK, path, samples_per_pixel, created_at)
crates(id PK, name, position, created_at)
crate_tracks(crate_id, track_id, position)
play_history(id PK, track_id, deck, started_at, ended_at, mixed_in_track_id)
jobs(id PK, track_id, kind, state, priority, attempts, last_error, updated_at)
schema_meta(version)
```

`jobs` doubles as the queue. The intended runtime queue is BullMQ (as
specified), which needs Redis; for a desktop app that is a real install
burden, so the plan is a `QueuePort` interface with a SQLite-backed driver by
default and a BullMQ driver when `REDIS_URL` is set. Same job semantics, no
mandatory Redis. Flagged in `docs/ROADMAP.md` as a deviation from the spec.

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

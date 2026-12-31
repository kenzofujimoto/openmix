# Delivery roadmap

Status legend: `[x]` implemented and tested · `[~]` partial · `[ ]` not started.
Every step ends with `npm run typecheck && npm test` green.

## [x] 1. Structure and architecture decisions
- npm workspaces monorepo, strict TypeScript, single Vitest config with coverage
  thresholds (90% statements/functions/lines, 85% branches).
- `@openmix/core` holds every domain type plus the pure DJ math, with no IO and no
  dependencies, so the tricky parts are testable in milliseconds.
- `docs/ARCHITECTURE.md`: three-process model (Electron main / renderer audio
  graph / Python worker), cache layout, pipeline state machine, audio graph,
  SQLite draft, dependency direction.
- `docs/LEGAL.md`: source-by-source ToS analysis and the grey-zone invariants.

## [x] 2. TrackSource abstraction + concrete providers
- `TrackSource` (`search` / `getMetadata` / `getStreamUrl`), honest
  `capabilities`, global `"<source>:<id>"` track ids, `license` on every track,
  expiring signed URLs.
- Implemented: `LocalFolderSource`, `JamendoSource`, `DeezerSource`,
  `YtdlpSource` (opt-in grey bridge, no catalog search).
- `SourceRegistry`: priority-ordered fan-out, per-source timeout, abort handling,
  `failures` reporting, ISRC de-duplication.
- Deliberate deviation from the brief: no Spotify-cookie player, no librespot
  catalogue streaming, no SpotDL, no Piped. Reasons and the legal alternatives are
  in `docs/LEGAL.md`. Mainstream catalogue playback is supported through the user's
  own files, which is the tier that actually works reliably.

## [~] 3. Python analysis worker + Node client
- **Done:** `services/python-worker` FastAPI app on 127.0.0.1 only (`/healthz`,
  `/capabilities`, `/analyze`, `/separate`), numpy-only baseline (ffmpeg decode →
  spectral flux onsets → autocorrelation + parabolic peak refinement + least-squares
  beat-grid fit → chroma/Krumhansl key with Camelot codes), plus
  `@openmix/analysis-worker` as the typed client (`WorkerUnavailableError` vs
  `StemsUnavailableError`, so the pipeline can distinguish "worker down" from
  "no model") and `toBeatGrid()` feeding `@openmix/core`'s grid maths.
- **Verified:** 37 pytest tests (including a live uvicorn server over HTTP) and
  `live/worker.live.test.ts`, which spawns the real worker, generates an 8 s click
  track with real ffmpeg and asserts BPM/beat spacing through the TS client.
  Measured accuracy on synthetic 8 s click tracks: 90→90.01, 120→120.05,
  128→128.00, 150→149.99 BPM with no phase drift.
- **Blocked on your approval:** the stem tier. `stems.py` imports demucs lazily and
  `/capabilities` reports `stems: false` with reasons, so `/separate` returns 503 and
  the pipeline degrades — that path is tested. Enabling real separation needs
  `pip install -r requirements-stems.txt` (demucs + the matching torchaudio wheel)
  on a venv; the machine has an RTX 3050 6 GB and torch already, but not torchaudio.
- Still to do here: `essentia`/`madmom` remain optional (licence gated), and the
  anticipatory-trigger wiring arrives with step 8.

## [ ] 4. AudioEngine: 2 decks, crossfader, EQ, stem channels
- `AudioEngine` class: deck graph (4 stem buffers + full mix → per-stem `GainNode`
  → 3-band `BiquadFilter` EQ → deck gain → crossfader → master limiter).
- `mute`/`solo` per stem, 8 hot cues, 4/8/16-beat loop rolls, editable beat grid,
  pitch fader ±8 % with key-lock (SoundTouchJS in an `AudioWorklet`).
- Sync buttons wired to `computeTempoSync` + `computePhaseOffset` from `@openmix/core`.
- Pure logic (graph shape, gain tables, loop/cue math, limiter headroom) unit-tested;
  real playback verified manually in the app.

## [ ] 5. Waveform cache
- ffmpeg peak extraction (`astats`/`aresample` → min/max per column) into
  `~/.openmix/waveforms/<trackid>.json`, plus a `ffmpeg.wasm` fallback path when the
  binary is missing, and Colour/energy rendering for two synced decks.

## [ ] 6. React UI
- Library/search view with source badges, licence column and attribution.
- Deck view: dual waveform, beat grid overlay, cue pads, stem strip with
  isolate-vocal, mixer with crossfader, VU and master limiter meter.
- Camelot compatibility indicator between decks (8A↔8B, 8A↔7A/9A, +7 boost).
- Keyboard mapping + MIDI/controller mapping (WebMIDI) for cue/pads/sync.

## [ ] 7. Library persistence
- `better-sqlite3` schema and migrations from `docs/ARCHITECTURE.md` §6, crates,
  play history with mixed-in links, waveform/stem cache bookkeeping, LRU disk quota.

## [ ] 8. End-to-end pipeline and acceptance
- `trackId → fetch → loudnorm → analyze → separate → ready` with a resumable queue,
  progress events over IPC, and the three stem layers (offline / anticipatory on
  deck load / real-time fallback).
- Acceptance run to record evidence:
  1. Jamendo search returns playable CC tracks with licences shown.
  2. Import a local MP3 → BPM/key/beat grid appear within seconds; playback starts
     immediately, before analysis finishes.
  3. Loading a second deck's track triggers anticipatory separation; the stem strip
     enables itself mid-countdown without a click.
  4. Vocal isolate on deck B over deck A: no dropout, A/B toggle within one frame.
  5. Sync + key-lock pitch test: 128 → 122 BPM stays in key, and `computePhaseOffset`
     lines beats up within a beat.
  6. Stems disabled (no GPU, `--no-worker`): everything else still works.

## Known deviations from the brief
1. **Mainstream catalogue without a subscription** — not implemented as specified.
   The shipped answer is own-files + Jamendo/Deezer previews + the opt-in yt-dlp
   bridge; `docs/LEGAL.md` explains the boundary.
2. **BullMQ** — needs Redis, which is a heavy requirement for a desktop app. Plan is
   a `QueuePort` with a SQLite driver by default and BullMQ when `REDIS_URL` exists.
3. **Rekordbox/Serato cloning** — UX reference only; no assets, formats or code reuse.

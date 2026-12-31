# OpenMix

Open-source DJ player/mixer (Rekordbox/Serato-inspired) built **in Rust** —
pluggable music sources, decks with crossfader / 3-band EQ / hot cues / loops /
beat sync, automatic BPM + key detection, and **AI stem separation with live
vocal isolate**. Everything runs locally; nothing paid is required.

> **Stack (since 2026-12-31):** one native Rust app (egui UI + cpal audio +
> rusqlite). The earlier Electron/Web Audio plan and its TypeScript workspace
> were replaced — see `docs/ARCHITECTURE.md` §1; the TS history is in git.
> The only non-Rust piece is the optional Python analysis worker (demucs/torch
> are a Python ecosystem) — the app runs fine without it.

Read `docs/LEGAL.md` before sharing this tool: it maps every music source and
every AI model to its ToS/licence status, including what we deliberately do
**not** implement (Spotify-cookie players, DRM removal) and why.

## Features

- **Sources** (`openmix-sources`): your own folders, Jamendo (Creative
  Commons, full length), Internet Archive (open search API, full length,
  per-item licence badges), Deezer (30 s previews, honest badges), opt-in
  SoundCloud via the official API (`SOUNDCLOUD_CLIENT_ID`), opt-in yt-dlp
  bridge (double-gated, grey-zone — off by default). One `TrackSource` trait;
  the registry fans out searches, isolates failures, de-dupes by ISRC.
- **Analysis** (`services/python-worker` + `openmix-worker`): BPM, beat grid
  and Camelot key in pure numpy via localhost HTTP; measured 120→120.05 BPM on
  click tracks with zero phase drift. Missing worker = graceful "not analysed",
  never a blocked deck.
- **Stems** (`demucs`): 4-stem separation with **one-tap acapella /
  instrumental** modes — per-stem mute/solo are gain ramps on the live graph,
  so they toggle inside a render quantum and never seek. Three layers:
  offline at import, anticipatory on deck load, and full-mix fallback when no
  GPU/model exists (verified degradation path).
- **Engine** (`openmix-audio`): ±8 % pitch fader with **WSOLA key-lock written
  in this repo** (pitch provably constant under tempo change in tests), 8 hot
  cues, 1/2/4/8/16-beat loops with grid quantisation and roll, editable beat
  grid, equal-power crossfader, soft-knee master limiter + tanh soft-clip,
  pre-fader headphone cue bus.
- **Sync**: `sync` = `compute_tempo_sync` (pitch fader) + `compute_phase_offset`
  (position nudge), verified on rendered audio.
- **Library** (`openmix-library`): bundled SQLite (WAL) — tracks, analyses,
  stem sets, hot cues, crates, play history with mixed-in links, waveform
  cache with LRU disk quota.
- **Pipeline** (`openmix-pipeline`): resumable job queue (SQLite-backed
  `QueuePort`; Redis/BullMQ optional later) driving
  `fetch → loudnorm → analyze → separate → waveform`, publishing progress
  events the UI consumes. Playback starts before any stage finishes.
- **Harmony**: Camelot wheel with compatibility badges (same/relative/adjacent/+7).

## Build & run

```bash
# prerequisites: Rust (rustup, any stable), ffmpeg + ffprobe on PATH,
# optionally python 3.13 for the analysis worker
cargo run --release            # the desktop app

cargo test --workspace         # 131 tests, offline-safe (some use ffmpeg)
cd services/python-worker
python -m pytest -q            # worker maths + API (37 tests)
```

Source gating (all optional; the app runs with none of them):

| env var | effect |
| --- | --- |
| `OPENMIX_MUSIC_DIR` | folder scanned by the local source (defaults to `~/Music`) |
| `JAMENDO_CLIENT_ID` | enables the Jamendo CC source ([devportal](https://devportal.jamendo.com/)) |
| `SOUNDCLOUD_CLIENT_ID` | enables SoundCloud via the official API (legacy keys only) |
| `OPENMIX_ALLOW_YTDLP=1` | enables the grey-zone yt-dlp bridge (URL-in, no catalog search) |
| `OPENMIX_ALLOW_SPOTIFY=1` + `SPOTIFY_CLIENT_ID` | enables the grey-zone Spotify adapter (needs your Premium account; first search opens the browser for OAuth — register an app at developer.spotify.com and add `http://127.0.0.1:8847/callback` as redirect URI) |

Internet Archive needs no key and is always on.

Live end-to-end (needs the worker running on 127.0.0.1:8765 — the app spawns
it automatically, or start it manually):

```bash
cargo test -p openmix-app --test live -- --ignored --nocapture
```

> On Windows with the `-gnu` toolchain, put a full mingw-w64 (winlibs) at the
> front of PATH so `rusqlite`'s bundled SQLite and rustc's `dlltool` step find
> matching 64-bit binutils; rustup's self-contained subset has no assembler.

Stem separation on GPU (optional, approved per-machine):

```bash
cd services/python-worker
python -m venv .venv
.venv/Scripts/python -m pip install --index-url https://download.pytorch.org/whl/cu126 torch==2.9.1 torchaudio==2.9.1
.venv/Scripts/python -m pip install -r requirements.txt -r requirements-stems.txt
.venv/Scripts/python bench_stems.py    # real separation benchmark + quality proxy
```

The app spawns `uvicorn openmix_worker.api:app` from that venv when present.
Without it (or without torch/demucs) `/capabilities` reports the reason, the
`separate` job is recorded as *skipped*, and everything else keeps working.

## Layout

```
crates/openmix-core        domain types, Camelot/key, beat grid, sync math
crates/openmix-sources     TrackSource adapters + SourceRegistry
crates/openmix-worker      typed HTTP client for the Python worker
crates/openmix-audio       decks, stems, EQ, WSOLA key-lock, limiter, cpal
crates/openmix-library     SQLite library, crates, history, cache quota
crates/openmix-pipeline    fetch → loudnorm → analyze → separate (resumable)
apps/openmix-app           egui desktop UI (the only binary)
services/python-worker     FastAPI numpy analysis + lazy demucs backend
docs/                      ARCHITECTURE.md · LEGAL.md · ROADMAP.md
```

## License

MIT OR Apache-2.0 (this code). Model weights, ffmpeg and provider terms are
each user-side responsibilities documented in `docs/LEGAL.md`.

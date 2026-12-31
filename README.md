# OpenMix

Open-source DJ player/mixer: multi-deck mixing, beat and harmonic sync, and AI
stem separation with live vocal isolate. Local-first, no paid service required.

**Status:** steps 1–3 are in (architecture, domain core, music sources, analysis
worker). The audio engine and UI are next — see `docs/ROADMAP.md`.

## Why these boundaries

OpenMix plays music you own or music that is licensed for reuse. It ships no
Spotify-cookie player, no catalogue ripping and no DRM paths: `docs/LEGAL.md`
records what was considered, what violates a ToS or copyright, and the legal
alternative for each. The grey-zone yt-dlp bridge is off unless you set both
`enabled: true` and `OPENMIX_ALLOW_YTDLP=1`, and it has no catalog search.

## Requirements

- Node 20+ (developed on Node 24), npm workspaces
- `ffmpeg` / `ffprobe` on PATH for normalisation, duration probes and waveforms
- Optional: NVIDIA GPU + Python 3.11+ for stem separation (falls back to CPU,
  then to "no stems")
- Optional: Jamendo developer `client_id` for the Jamendo source

## Setup

```bash
npm install
npm test              # vitest, all packages: no network, no python (ffprobe is used)
npm run test:coverage # with the coverage thresholds enforced
npm run test:live     # real Deezer, real ffmpeg/ffprobe, spawns the Python worker
npm run typecheck     # tsc --noEmit over every package

cd services/python-worker
python -m pytest -q   # worker maths, API layer and a live uvicorn round trip
```

## Analysing a track today

```bash
cd services/python-worker
python -m openmix_worker --port 8765      # binds 127.0.0.1 only
```

```ts
import { WorkerClient, toBeatGrid } from '@openmix/analysis-worker';

const worker = new WorkerClient({ baseUrl: 'http://127.0.0.1:8765' });
const caps = await worker.capabilities();   // { torch, demucs, stems, device, reasons }
const analysis = await worker.analyze('C:\\Music\\Artist - Track.mp3');
console.log(analysis.bpm, analysis.key.camelot, toBeatGrid(analysis));
```

When `caps.stems` is false, `separate()` throws `StemsUnavailableError` and the
pipeline skips the stem tier — playback never waits on it.

## Using the source layer today

```ts
import { SourceRegistry, DeezerSource, JamendoSource, LocalFolderSource, SOURCE_PRIORITY } from '@openmix/sources';

const registry = new SourceRegistry()
  .register(new LocalFolderSource({ root: 'C:\\Music' }), SOURCE_PRIORITY.local)
  .register(new JamendoSource({ clientId: process.env.JAMENDO_CLIENT_ID ?? '' }), SOURCE_PRIORITY.jamendo)
  .register(new DeezerSource(), SOURCE_PRIORITY.deezer);

const { tracks, failures } = await registry.searchAll({ text: 'moonlight', limit: 30 }, { perSourceTimeoutMs: 4000 });
for (const track of tracks) {
  console.log(`${track.artist} - ${track.title} [${track.source}] ${track.license.name}`);
}
// One provider being down is reported, never thrown:
failures.forEach((f) => console.warn(`${f.source}: ${f.message}`));

const stream = await registry.getStreamUrl(tracks[0]!.id); // global "<source>:<id>"
```

Domain helpers live in `@openmix/core` and are pure:

```ts
import { computeTempoSync, computePhaseOffset, keyToCamelot, harmonicCompatibility, snapToGrid } from '@openmix/core';

computeTempoSync(128, 120).pitchPercent;              // +6.667 % to match 128 BPM
keyToCamelot({ tonic: 'A', mode: 'minor' });           // '8A'
harmonicCompatibility('8A', '8B').compatible;          // true (relative key)
snapToGrid({ anchorSec: 0.1, bpm: 120, beatsPerBar: 4 }, 0.4); // 0.6 -> bar line
```

## Layout

```
packages/core              domain types, Camelot/key, beat grid, sync math
packages/sources           TrackSource adapters + SourceRegistry
packages/analysis-worker   typed client for the Python worker
packages/library           SQLite library, crates, play history      (planned)
packages/pipeline          download → normalize → analyze → stems    (planned)
packages/audio-engine      decks, stems, EQ, crossfader, limiter     (planned)
services/python-worker     numpy baseline + lazy demucs backend      (baseline done)
apps/desktop               Electron + React UI                       (planned)
live/                      live tests: Deezer, ffmpeg, spawned Python worker
docs/                      ARCHITECTURE.md · LEGAL.md · ROADMAP.md
```

## License

To be finalised before the first public release; the dependency licence audit in
`docs/LEGAL.md` §3 gates this choice (Essentia is AGPL, aubio is GPL, ffmpeg
builds may be GPL).

# Delivery roadmap

Status legend: `[x]` implemented and tested · `[~]` partial · `[ ]` not started.

**2026-12-31 pivot:** the brief changed from Electron/Web Audio/TypeScript to
**Rust**. Steps 1–3 shipped first in TypeScript (green, in git history:
197 vitest + 5 live + 37 pytest), and were then ported 1:1 to Rust crates with
their test suites; the Python worker (step 3) is unchanged by the pivot. Steps
4–8 were built directly in Rust. Every step ends with `cargo test` green.

## [x] 1. Structure and architecture decisions
- Cargo workspace, six library crates + one app; `openmix-core` holds every
  domain type plus the pure DJ math with no IO, so the tricky parts are
  testable in milliseconds (this principle survived both languages).
- `docs/ARCHITECTURE.md`: native process model (one Rust process + optional
  Python worker), audio graph, cache layout, pipeline state machine, SQLite
  schema. `docs/LEGAL.md`: source-by-source ToS/licence matrix.

## [x] 2. TrackSource abstraction + concrete providers
- `TrackSource` (`search`/`get_metadata`/`get_stream_url`), honest
  `capabilities`, global `"<source>:<id>"` ids, `license` on every track,
  expiring signed URLs (`parse_signed_expiry`, live-verified on Deezer).
- Implemented: `LocalFolderSource`, `DeezerSource`, `JamendoSource`,
  `YtdlpSource` (opt-in grey bridge, no catalog search).
- `SourceRegistry`: priority-ordered fan-out on threads, per-source timeout,
  ISRC de-duplication, failure reporting.
- Deliberate deviations (unchanged): no Spotify-cookie player, no librespot
  catalogue streaming, no SpotDL, no Piped, no DRM paths — `docs/LEGAL.md`.

## [x] 3. Python analysis worker + typed clients
- `services/python-worker` FastAPI on 127.0.0.1 only (`/healthz`,
  `/capabilities`, `/analyze`, `/separate`); numpy-only baseline (ffmpeg decode
  → spectral-flux onsets → autocorrelation + parabolic refinement +
  least-squares grid fit → chroma/Krumhansl key with Camelot codes). Measured:
  90→90.01, 120→120.05, 128→128.00, 150→149.99 BPM, no phase drift.
- Clients for both worlds remain honest: the TS client stayed in git history;
  `openmix-worker` is the Rust typed client (`WorkerErrorKind::Unavailable` vs
  `StemsUnavailable` → the pipeline degrades instead of throwing).
- Stems tier now installed: project venv with torch/torchaudio 2.9.1+cu126
  (CUDA visible on the RTX 3050) + demucs 4.1.0. One real-behaviour fix landed
  here: two-stems mode is a flag on `htdemucs`, there is no `htdemucs_2`
  checkpoint (`stems.py` had that wrong before any GPU run).
- `bench_stems.py` runs the acceptance benchmark (4-stem + vocals-only on GPU,
  htdemucs on CPU, spectral quality proxies); results recorded below.

## [x] 4. Audio engine (Rust) — decks, crossfader, EQ, stem channels
- `openmix-audio::AudioEngine`: 4 stem channels + full mix → per-stem gains →
  3-band RBJ biquad EQ → fader/mute → crossfader → master soft limiter → tanh
  soft-clip → master gain → cpal callback. First compile+test run fixed three
  real DSP bugs: HighShelf reused the LowShelf denominator (curve plateaued at
  half gain), the soft-clip normalisation tripled quiet signal, and the limiter
  readout returned negative dB.
- 8 hot cues (CDJ pad semantics), 1/2/4/8/16-beat grid-quantised loops with
  roll and exit-resume, editable beat grid that preserves musical position.
- Pitch ±8 % with key-lock — **WSOLA implemented in this repo**
  (`stretch.rs`) instead of SoundTouchJS; key-lock-off is a linear resample
  (vinyl). The first GPU-era test run exposed two classic WSOLA traps, both
  fixed with evidence: overlap windows must be weighted-normalised (plain hann
  at hop/4 sums to 2.0 → +6 dB passthrough) and correlation ties on pure tones
  must break toward the nominal position, not the extreme of the seek window
  (measured: passthrough RMS ratio 1.000; 440 Hz stays 440 Hz at ±8 % tempo).
- Sync wired to `compute_tempo_sync` + `compute_phase_offset`; monitor bus is
  pre-fader like hardware cueing.

## [x] 5. Waveform cache
- `compute_peaks` (min/max/rms per column) from decoded buffers; the pipeline
  `waveform` job writes `~/.openmix/waveforms/<slug>.json`; library table +
  LRU quota eviction (`enforce_waveform_quota`) do the bookkeeping.
- Deferred: the ffmpeg.wasm-style no-binary fallback — the native app already
  degrades by rendering the plain peak-less placeholder; noted under deviations.

## [x] 6. egui desktop UI (replaces the React/Electron UI)
- Library/search view: source-merged results with licence column and
  attribution text; load-to-A/B buttons.
- Deck view: waveform with beat-grid overlay + playhead, cue pads (left
  trigger, right-click clear), loop row, stem strip with mute/solo and
  one-tap acapella/instrumental, EQ, pitch slider + key-lock, sync button.
- Mixer: crossfader + curve select, master dB, A/B/master meters, limiter
  reduction readout. Camelot compatibility badge between decks
  (same/relative/adjacent/+7, red on clash).
- Deferred: MIDI controller mapping (needs `midir`; UI hooks ready) and
  crate-management widgets (backend in `openmix-library` is complete).

## [x] 7. Library persistence (rusqlite, bundled SQLite)
- Schema migrated per `docs/ARCHITECTURE.md` §7: tracks, analyses, stem_sets +
  stems, cues, waveforms, crates, play history (with mixed-in links), jobs.
- WAL mode; waveform LRU quota returns paths for unlinking.

## [x] 8. End-to-end pipeline
- `fetch → loudnorm → analyze → separate → waveform` as a resumable SQLite
  queue (`QueuePort`), priority-ordered, idempotent enqueue, stale-`running`
  crash recovery, progress events consumed by the UI thread.
- Three stem layers in place: offline at import, anticipatory
  (`prefetch_stems`, priority 5) on deck load, and full-mix fallback when
  `/separate` answers 503 — the job records `skipped`, decks keep playing.
- Acceptance checklist to run in the app (recorded as evidence):
  1. Jamendo search returns playable CC tracks with licences shown.
  2. Import a local MP3 → playback starts before analysis finishes; BPM/key
     land within seconds.
  3. Deck-load triggers anticipatory separation; the stem strip enables itself
     without a click (`stems ready` status + `attach_stems` mid-playback,
     covered by the integration test of the same name).
  4. Vocal isolate over a playing deck: gain ramps only, toggles inside one
     render quantum (tested: isolation changes rendered tone energy).
  5. 128→120 BPM sync stays in key (key-lock on) and `compute_phase_offset`
     lines beats up (tested: phase held across 2 s of rendered audio).
  6. Worker absent (`--no-worker`/no venv): search, play, mix, cues, loops all
     still work (tested by the offline stub paths).

## Known deviations from the brief
1. **Rust, not Electron** (user decision 2026-12-31): one native process;
   egui UI; cpal audio; rusqlite. The TS workspace is retired to git history.
2. **Mainstream catalogue without a subscription** — not implemented as
   specified. The shipped answer is own-files + Jamendo/Internet Archive/
   SoundCloud previews-and-full-length + Deezer previews + the opt-in yt-dlp
   bridge; `docs/LEGAL.md` explains the boundary and why librespot/Bandcamp
   are not it.
3. **BullMQ** — needs Redis; shipped the planned `QueuePort` with the SQLite
   driver as default. A Redis driver can follow behind the same trait.
4. **SoundTouchJS/Worklet key-lock** — replaced by our own WSOLA
   (`stretch.rs`), which is unit-tested on synthetic audio; the browser
   fallback (`preservesPitch`) no longer applies post-Electron.
5. **WebMIDI controller mapping** — deferred to v1.1; everything else in the
   step-6 UI list shipped in egui (React itself dropped with the pivot).
6. **Rekordbox/Serato cloning** — UX reference only; no assets, formats or
   code reuse (Mixxx consulted as behaviour reference only, no GPL code).

## Stem benchmark results (RTX 3050 6 GB, 30 s synthetic mix, htdemucs)

`bench_stems.py`, 2026-12-31, full pass against the venv worker:

| measurement | value |
| --- | --- |
| /analyze (BPM+key, worker cold fixtures) | **0.33 s**, 120.00 BPM, key 8A |
| /separate 4-stem, CUDA | **6.8 s** → vocals, drums, bass, other |
| /separate two-stems vocals, CUDA | **5.0 s** → vocals, no_vocals |
| /separate 4-stem, CPU-only (`CUDA_VISIBLE_DEVICES=-1`) | **29.1 s** |
| GPU speed-up | ≈ 4.3× |

Quality proxies (band energy per stem, share of that stem's spectrum):

| stem | 20–150 Hz | 400–700 Hz | 6–16 kHz |
| --- | --- | --- | --- |
| vocals | 0.022 | 0.096 | 0.140 |
| drums | 0.040 | 0.030 | 0.324 |
| bass | 0.104 | 0.143 | 0.004 |
| other | 0.024 | 0.096 | 0.028 |

The fixture put bass energy at 55/110 Hz, melody at 110–330 Hz, vibrato tone at
~523 Hz and a 4 Hz-modulated noise hat up top; the splits above are consistent
with that source assignment (bass keeps the low band, drums keep the air band,
`no_vocals` in two-stems mode holds the 110 Hz peak the melody/vibraphone
contribute). 6 GB VRAM handled htdemucs 4-stem at 30 s without chunk errors.

## Test suite state (final, this machine)

```text
cargo test --workspace                      137 passed / 0 failed
  openmix-core   21 · openmix-sources 43 · openmix-worker 11
  openmix-audio  26 lib + 16 mixer integration
  openmix-library 7 · openmix-pipeline 5 · openmix-app 2
  openmix-spotify 6
cargo test -p openmix-app --test live -- --ignored   3 passed
  (health/capabilities + real /analyze 119.95 BPM of a 120 BPM click track
   + real /separate → 4 flac stems decoded by ffmpeg, attached to a live deck)
cargo test -p openmix-sources live_search -- --ignored   1 passed
  (real archive.org search → track mapping → resolvable download URL)
python -m pytest -q (services/python-worker)  37 passed
```

Roadmap acceptance checklist items 3–6 are executed by the `mixer.rs`
integration tests (`attach_stems` mid-playback, isolation gain ramps,
128→120 sync phase hold, offline stubs); items 1–2 run inside the desktop app.

## Addendum 2026-12-31 (b): full-length source expansion

Asked to add the "full track" providers people keep suggesting. Outcome,
each verified against the live service the same day:

| suggestion | shipped? | evidence |
| --- | --- | --- |
| Internet Archive | **yes** — `InternetArchiveSource`, on by default | `advancedsearch.php` + `/metadata/{id}` are open, keyless and returned live data; ignored live test resolves a 6 964 s full MP3 URL |
| SoundCloud | **yes** — `SoundCloudSource`, gated on `SOUNDCLOUD_CLIENT_ID` | official API live (401 without key, as expected); registrations closed since 2023 so it can only be opt-in |
| librespot / "Spotify inteiro grátis" | **no** | the circulating claim is stale: librespot is Premium-only (non-premium `exit(1)` in 0.8.0), Spotify's key-delivery cutoff (issue #1649, locked) breaks most accounts with `audio key error 0 1`, and maintainers were told not to pursue circumvention (#1583). It would also violate this repo's own §5 invariants (DRM). |
| Bandcamp | **no** | `bandcamp.com/search?fmt=json` answered with a JS "Client Challenge" page in a live probe — no plain-HTTP path exists; buying/downloading from the artist page + local import is the sanctioned route |
| Piped/Invidious | **no** | same catalog as the already-gated yt-dlp bridge, weaker infra, same ToS analysis |

New tests: 13 (8 archive mapping/licence/paging + 5 soundcloud gating/mapping),
suite 117 → 131. `docs/LEGAL.md` rows and `docs/ARCHITECTURE.md` §4 updated
with the evidence dates.

## Addendum 2026-12-31 (c): gated Spotify adapter (owner decision)

The (b) row ruled librespot out on legal grounds. The owner then decided, on
2026-12-31, to ship it anyway behind an explicit opt-in — the ToS/account risk
is the user's to accept, and `docs/LEGAL.md` §5 invariant #2 was rewritten with
that dated exception rather than left contradicted by the code. Shipped as its
own crate so the default build's legality never depends on it:

- `crates/openmix-spotify` — `SpotifySource` (implements `TrackSource`) over a
  `SpotifyBackend` trait, the same seam pattern `YtdlpSource`/`CommandRunner`
  use, so mapping + gating are unit-tested without an account.
- `LibrespotBackend` (librespot 0.8.0 as a *library*): OAuth authorization-code
  + PKCE via `librespot-oauth` (opens the user's own browser, no credential
  harvesting, token cached at `~/.openmix/spotify/token.json`), Web API
  search/metadata with the Bearer token, and `librespot-audio` decrypting the
  **played track** to `~/.openmix/spotify/{id}.ogg` — decks then treat it as a
  local file (seek/loop/stretch for free, since `processors::to_local_path`
  already understands `file://`).
- Triple gate: `enabled: true` **and** `OPENMIX_ALLOW_SPOTIFY=1` **and**
  `SPOTIFY_CLIENT_ID` (app registered at developer.spotify.com with redirect
  `http://127.0.0.1:8847/callback`). Registered at `PRIORITY_GREY_ZONE` so a
  licensed source always wins the dedupe.
- No circumvention tricks: `offline_download: false`, `LicenseKind::Unknown`
  with personal-use attribution, and Spotify's key-delivery refusal
  (`audio key error`, librespot #1649) is surfaced verbatim with a plain
  explanation, never evaded. Whether any given Premium account can obtain keys
  is a server-side condition the code cannot change — the live test will show
  which side of #1649 this account is on.
- Build fix worth remembering: librespot-core's build script pulls two
  `vergen-lib` majors through `vergen-gitcl`; `vergen` is pinned to 9.0.6 in
  the (committed) `Cargo.lock`.

New tests: 6 (double-gate, client-id requirement, licence mapping,
search/stream via stub backend, Windows `file://`, Web API payload shape).
Suite 131 → 137.

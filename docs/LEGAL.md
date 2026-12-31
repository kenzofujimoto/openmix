# Legal and ToS boundaries

This is a design document, not legal advice. Anything marked **grey** or
**not implemented** was considered and deliberately left out; anything marked
**clean** ships in the default build.

## 1. Music sources

| Source | Status | Why | Legal alternative we ship |
| --- | --- | --- | --- |
| User's own files (`LocalFolderSource`) | **clean** | You own the copy; local playback and analysis are the normal use of a purchased file. Publishing an extracted acapella is still a derivative work — `license.allowsRemix` stays `false` for `user-owned`. | — |
| Deezer public API (`DeezerSource`) | **clean** | Documented open API, 30 s previews are the payload Deezer publishes for third-party previews. No full-length audio is requested, `isPreview: true` is set, and the signed URL's `exp` claim is honoured. | — |
| Jamendo API (`JamendoSource`) | **clean** | Creative Commons catalogue, full length. API terms: free for non-commercial use (commercial integration needs a Jamendo licence), attribution to artist + Jamendo with a track link is mandatory. We store `attribution`/`sourceUrl` for every track and `parseCcLicense` turns the deed URL into `allowsRemix`/`allowsCommercial` flags. | — |
| Internet Archive (`InternetArchiveSource`) | **clean, on by default** | `advancedsearch.php` is a public, keyless Solr API and `/metadata/{id}` is the documented file listing; files are served by the archive itself for download — that is the site's purpose. Rights are per-item, so `licenseurl` is parsed (CC → remix/commercial flags, publicdomain → open) and items without a stated licence degrade to `Unknown` with `allowsRemix: false`: play and analyse freely, publish edits only when the item says so. | — |
| SoundCloud official API (`SoundCloudSource`) | **clean, opt-in** | Uses the sanctioned v2 endpoints (`/tracks?q=`, `/tracks/{id}/stream`) with a `client_id`; no scraping, non-`streamable` tracks are filtered out and `downloadable` drives the offline flag. Caveat: SoundCloud stopped approving new API applications in 2023, so this only works with a legacy client id — hence `SOUNDCLOUD_CLIENT_ID` gating instead of default enablement. | Own uploads, Jamendo |
| Bandcamp | **not implemented** | No official public search/stream API; the community endpoints (`bandcamp.com/search?fmt=json`, `data-tralbum` scraping) sit behind a JS "Client Challenge" for non-browser clients — verified live 2026-12-31 — and bypassing it breaches their ToS. | Buy/download from the artist page, then import via `LocalFolderSource` |
| Free Music Archive | planned | CC catalogue, same class as Jamendo. Not wired yet: the current API requires an approved key, so it needs a credentials path in the settings UI first. | — |
| Last.fm API | planned, metadata only | Metadata/scrobbling; no audio. Non-commercial unless agreed otherwise, and rate limits are enforced (we must not cache or redistribute their data beyond the terms). | — |
| `spotify-free-api-player` (browser-cookie playback control) | **not implemented** | Reads session cookies out of the user's browser and uses them to drive Spotify, and its stated purpose is defeating the Premium gate. That is credential handling of another service plus circumvention of an access control, and it breaks Spotify's ToS. | Own files, or a licensed DJ service (Beatport DJ, Beatsource, Tidal DJ, SoundiX) |
| `librespot` as a Premium stream source (`openmix-spotify`, `SpotifySource`) | **grey, opt-in, off by default** (owner decision 2026-12-31) | Streams full tracks through the unofficial MIT librespot library: OAuth PKCE login in the user's own browser (no credential harvesting), Web API for search/metadata, and decryption of the played track into a private cache file. Still breaches Spotify's ToS (third-party clients are prohibited), the account risk is the user's, and Spotify's server-side key-delivery rollout (librespot issue #1649) refuses keys for many accounts — the adapter surfaces that error verbatim rather than trying to evade it. Requires `enabled: true` **and** `OPENMIX_ALLOW_SPOTIFY=1` **and** `SPOTIFY_CLIENT_ID`; tracks carry `allowsRemix: false` / `allowsDownload: false` so no export path treats them as cleared material. | Beatport Streaming / Beatsource LINK (official DJ APIs), own purchases |
| SpotDL | **not implemented** | Batch-download of Spotify-tagged tracks, sourced from YouTube. Copyright infringement in most territories and against both platforms' ToS. | Jamendo / FMA / own purchases |
| YouTube via yt-dlp (`YtdlpSource`) | **grey, opt-in, off by default** | Downloading streaming audio breaches the source service's ToS and, for commercial releases, copyright. The adapter (a) is constructed only with `enabled: true` **and** `OPENMIX_ALLOW_YTDLP=1`, (b) exposes **no** catalog search, (c) accepts only a URL the user supplies, (d) never writes extracted audio into the user's music folder, and (e) always tags the track `license.kind = 'unknown'` with a warning attribution so the UI cannot present it as cleared material. | Same as above |
| Piped / Invidious instances | **not implemented** | Third-party YouTube front-ends with no terms granting download rights; unstable and the same infringement analysis as YouTube applies. They would also duplicate the gated `YtdlpSource`, which reaches the same material through a far better-maintained resolver. | — |
| DRM-protected files, Widevine/FairPlay paths | **out of scope** | Anti-circumvention (DMCA §1201 and EU/BR equivalents). Not to be attempted in this codebase. | — |

Rate limits: every provider goes through the injected JSON transport
(`openmix-sources/src/fetch.rs`), which retries
once on `429`/`5xx` and honours `Retry-After`. Do not add parallel prefetch loops
against Deezer/Jamendo/Last.fm; keep the fetch budget at user-action speed.

## 2. Stem separation and acapellas

- **Separating a track you own, for your own set**, is the case most copyright
  regimes treat as private/transformatory use, and it is what the offline and
  real-time layers do.
- **Publishing the result** (acapella on SoundCloud/YouTube, stem pack, remix
  upload) is a derivative work and needs the rightsholder's permission — unless
  the source track's licence grants adaptations. The UI must therefore:
  - show `license.name` and `allowsRemix` next to every export button,
  - disable "publish/export stem pack" for `allowsRemix: false`,
  - for `user-owned` tracks, offer export but label it
    "private use only — distribution needs a licence".
  This is why `parseCcLicense` maps `ND` → `allowsRemix: false` and the local
  source reports `allowsRemix: false`.
- Jamendo/FMA material is the clean path for stem work you intend to publish:
  CC-BY and CC-BY-SA allow adaptations, CC-BY-NC limits commercial use, and
  CC-*-ND forbids them entirely.

## 3. Model and library licences

Check each licence before bundling weights or linking a library — the app's own
licence must not silently absorb a copyleft dependency.

| Component | Role | Licence note |
| --- | --- | --- |
| Demucs | offline stems | MIT code; **check the weight licence** per checkpoint |
| Stem Fission | offline stems, MIT per repo | code MIT; verify the released weights before redistribution |
| UVR / MDX-Net models | vocal isolate | model licences vary, several are non-commercial — verify per checkpoint |
| onnxruntime (node) | real-time inference | MIT |
| ffmpeg / ffmpeg.wasm | decode, loudnorm, peaks | build is usually LGPL or GPL (`--enable-gpl` ⇒ GPL): ship the matching build and offer the source |
| Essentia / essentia.js | BPM, key | **AGPL-3.0** (dual-licensed commercially) — a hard trigger for copyleft review |
| aubio | onset/beat | GPL — treat like Essentia |
| librosa | tempo/key prior | ISC (safe) |
| madmom | beat tracking | verify current licence terms before bundling |
| BullMQ | job queue | MIT, but requires Redis; see `docs/ROADMAP.md` deviation |
| better-sqlite3 | library | MIT |
| wavesurfer.js | waveform UI | BSD-3 |
| SoundTouchJS | pitch/time stretch | verify: upstream SoundTouch is LGPL |
| Mixxx | behaviour reference only | GPL — no code reuse into this tree |

## 4. Branding

"Rekordbox", "Serato", "VirtualDJ" and "Spotify" are their owners' trademarks.
Describe features generically ("pro-style DJ layout", "industry-standard DJ
software"); never imply endorsement, never copy their assets, fonts, icons or
skins, and do not scrape their UIs for reference material.

## 5. Non-negotiable invariants for contributors

1. No code that reads browser cookies, token stores or keychains of another service.
2. No DRM circumvention is bundled or silently enabled. The one sanctioned
   exception is the double-gated Spotify adapter (owner decision, dated
   2026-12-31, row above): user's own OAuth login, no bulk export, no evasion
   of Spotify's key-delivery refusals. Anything else in that class stays out
   unless the owner amends this file with a new dated decision.
3. Grey-zone adapters are off by default, require an env flag **and** an explicit
   option, and never expose bulk catalog access.
4. Every `TrackMetadata` carries a `license` and the UI surfaces it.
5. Export/publish controls follow `license.allowsRemix`.
6. Attribution lines required by a provider are rendered, not stored-and-forgotten.

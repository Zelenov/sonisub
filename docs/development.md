# Development

How sonisub is built, tested and released.

## Code layout

| Module | Does |
|---|---|
| `src/job.rs` | **one file**: media → audio → Soniox → every output, cleanup. `job::process(input, output, &Options, client)` |
| `src/audio.rs` | audio track → 16 kHz mono FLAC (built-in decoder or ffmpeg) |
| `src/tracks.rs`, `src/mp4.rs` | the audio tracks of a file, and which are transcribed; names and start times from an MP4's header |
| `src/merge.rs` | transcripts of several tracks → one: speakers per track, speech heard twice, order in time |
| `src/partial.rs` | tracks paid for by a run that failed on a later one, for the next run |
| `src/soniox.rs` | Soniox REST client, error types, remote cleanup guard; `soniox::words` reads a transcript as words |
| `src/languages.rs` | language codes `-l` takes, from Soniox (`languages::fetch(client)`) |
| `src/srt.rs`, `src/premiere.rs` | a Soniox transcript straight to SRT / Premiere Pro transcript, through `captions` |
| `src/cancel.rs` | Ctrl+C flag and per-job `CancelToken` |
| `src/main.rs`, `src/cli.rs`, `src/ui.rs` | command line only: arguments, the list of files, log, stopping on fatal errors, the batch bar and its ETA |

Words → cues → every subtitle format, and the CAPT format, are the [`captions`](https://crates.io/crates/captions)
crate from [capt-rust](https://github.com/Zelenov/capt-rust), with `captions-wasm` (the same in the browser).

## Tests

```sh
cargo test                            # offline: subtitles, audio, the whole job against a mock Soniox
cargo test --test live -- --ignored   # real Soniox round trip (needs SONIOX_API_KEY)
```

`tests/fixtures` is real Soniox output, made with Soniox TTS by `scripts/make-fixture.sh`:
`dialog` (English voices plus a Russian and a Spanish line), `punctuation` (dense punctuation, abbreviations,
numbers, a sentence without commas), `nospeech` (noise and music: Soniox's empty transcript), plus `noaudio.mp4`
and `silence.m4a`, and the files with several tracks (`two-tracks.mp4` and `.mkv`, `silent-default.mp4`, `silent-stereo-default.mp4`,
`dual-mono.m4a`,
made by `scripts/make-track-fixtures.sh`). Each of the first three has the video, the transcript and expected subtitles for the default, `-u` and `-s`
layouts, and `dialog`/`punctuation` the expected Premiere transcript. `dialog.capt` and the hand-written
`marks.capt` have every other output; `BLESS=1 cargo test --test outputs` rewrites those. Review the diff before
committing regenerated fixtures. `tests/render` is a copy of capt-rust's `captions-wasm/tests/cases/mod.rs` and
`captions-wasm/tests/expected` at the `captions` version in `Cargo.lock` (CI compares them):
`cargo test --test wasm_render` checks `sonisub render` writes those files. A new `captions` version
brings its copy along.

## Building for other platforms

```sh
cargo build --release                                   # this machine
cargo build --release --target x86_64-unknown-linux-gnu # needs the target + linker
cargo build --release --target aarch64-apple-darwin     # build on a Mac
```

TLS is rustls, so there is no OpenSSL dependency.

## Releases

`.github/workflows/release.yml` runs when `version.md` changes. The first line of `version.md` (`# 0.1.0`)
is the version and must match `version` in `Cargo.toml`; the section under it becomes the release notes.
The workflow runs the tests and builds Windows x64, Linux x64 and macOS arm64.

- Push to `main`: a published release `vX.Y.Z` (skipped if that release already exists).
- Push to any other branch: a draft `vX.Y.Z-<branch>`, rebuilt on every push.
- From `main`, [`sonisub`](https://crates.io/crates/sonisub) is also published to crates.io (needs the
  `CARGO_REGISTRY_TOKEN` secret); a version already there is skipped.

To release: bump `version` in `Cargo.toml`, add a new `# X.Y.Z` section at the top of `version.md`, commit, push.

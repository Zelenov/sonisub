# Development

How sonisub is built, tested and released.

## Code layout

| Module | Does |
|---|---|
| `src/job.rs` | **one file**: media → audio → Soniox → every output, cleanup. `job::process(input, output, &Options, client)` |
| `src/audio.rs` | audio track → 16 kHz mono FLAC (built-in decoder or ffmpeg) |
| `src/soniox.rs` | Soniox REST client, error types, remote cleanup guard; `soniox::words` reads a transcript as words |
| `src/languages.rs` | language codes `-l` takes, from Soniox (`languages::fetch(client)`) |
| `captions/` | the [`captions`](../captions/README.md) crate: words → cues → every subtitle format, and the CAPT format; no Soniox |
| `captions-wasm/` | `captions` in the browser (WebAssembly, an npm package); see below |
| `src/srt.rs`, `src/premiere.rs` | a Soniox transcript straight to SRT / Premiere Pro transcript, through `captions` |
| `src/cancel.rs` | Ctrl+C flag and per-job `CancelToken` |
| `src/main.rs`, `src/cli.rs`, `src/ui.rs` | command line only: arguments, the list of files, log, stopping on fatal errors, the batch bar and its ETA |

## Tests

```sh
cargo test                            # offline: subtitles, audio, the whole job against a mock Soniox
cargo test --test live -- --ignored   # real Soniox round trip (needs SONIOX_API_KEY)
cd captions-wasm && wasm-pack test --node   # captions-wasm gives what sonisub render writes
```

`tests/fixtures` is real Soniox output, made with Soniox TTS by `scripts/make-fixture.sh`:
`dialog` (English voices plus a Russian and a Spanish line), `punctuation` (dense punctuation, abbreviations,
numbers, a sentence without commas), `nospeech` (noise and music: Soniox's empty transcript), plus `noaudio.mp4`
and `silence.m4a`. Each has the video, the transcript and expected subtitles for the default, `-u` and `-s`
layouts, and `dialog`/`punctuation` the expected Premiere transcript. `dialog.capt` and the hand-written
`marks.capt` have every other output; `BLESS=1 cargo test --test outputs` rewrites those. Review the diff before
committing regenerated fixtures. `captions-wasm/tests/expected` is what `sonisub render` writes for the cases in
`captions-wasm/tests/cases`; `BLESS=1 cargo test --test wasm_render` rewrites them.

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
The workflow runs the tests and builds Windows x64, Linux x64 and macOS arm64, and the browser package
`captions-wasm-<captions version>.tgz`.

- Push to `main`: a published release `vX.Y.Z` (skipped if that release already exists).
- Push to any other branch: a draft `vX.Y.Z-<branch>`, rebuilt on every push.
- From `main`, the crates are also published to crates.io, [`captions`](https://crates.io/crates/captions) first,
  then [`sonisub`](https://crates.io/crates/sonisub) (needs the `CARGO_REGISTRY_TOKEN` secret); a version already
  there is skipped. A change to `captions/` needs a new `version` in `captions/Cargo.toml`: the release fails if the
  published `captions` differs from the repository's.

To release: bump `version` in `Cargo.toml`, add a new `# X.Y.Z` section at the top of `version.md`, commit, push.

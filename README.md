# sonisub

<img src="https://raw.githubusercontent.com/Zelenov/sonisub/main/docs/icon/sonisub-256.png" align="left" width="128" height="128" alt="sonisub icon">

Subtitles for your videos and audio, from one command. Point sonisub at a clip or a whole folder of
footage and it writes subtitles next to every file: speakers told apart, many languages, even mixed in
one clip.

<br clear="left">

```sh
sonisub clip.MP4      # clip.srt next to the video
sonisub E:/Footage -r # every video in the folder and its subfolders
```

What it can make:

- **Subtitles**: SRT, WebVTT, ASS (a colour per speaker, word-by-word karaoke), TTML, YouTube's SBV and YTT, LRC.
- **Premiere Pro transcripts**: text-based editing, captions and search on the clip.
- **DaVinci Resolve** Fairlight ADR cue lists.
- **Plain text transcripts** to read and search.

Speech recognition is [Soniox](https://soniox.com): you need your own Soniox API key and pay Soniox about
$0.10 per hour of audio. `-n` shows what a folder will cost before anything is sent, and a file is never paid for twice.

## Download

Get the build for your system from [Releases](https://github.com/Zelenov/sonisub/releases/latest):

| System | File |
|---|---|
| Windows x64 | `sonisub-windows-x64-vX.Y.Z.zip` |
| Linux x64 | `sonisub-linux-x64-vX.Y.Z.tar.gz` |
| macOS (Apple Silicon) | `sonisub-macos-arm64-vX.Y.Z.tar.gz` |

Unpack it and put `sonisub` / `sonisub.exe` anywhere on `PATH`. Nothing else to install. On macOS, if the
binary is blocked as downloaded from the internet, run `xattr -d com.apple.quarantine sonisub` once.

With Rust installed you can build it instead: `cargo install sonisub`.

## API key

Create a key in the [Soniox console](https://console.soniox.com) and set `SONIOX_API_KEY` (or pass `--api-key`).

## What happens to your files

sonisub takes the audio track from the file (MP4, MOV, MKV, M4A, MP3, WAV, FLAC, OGG...; `ffmpeg`, if you have
it, covers anything else), uploads it to Soniox, and writes the subtitles. The uploaded audio and Soniox's copy
of the transcription are deleted afterwards, also on errors and Ctrl+C. The transcript is kept next to your file
as `clip.soniox.json` (`--no-json` to drop it), so other formats and layouts are made from it later for free.

## Examples

```sh
sonisub .                                 # every media file in this folder
sonisub E:/Kenya -r -F "*.MP4" -n         # subfolders too, only .MP4, show the plan and cost, change nothing
sonisub *.MP4                             # .srt next to every video, existing ones skipped
sonisub clip.MP4 -f -o subs/clip.srt      # overwrite, explicit output
sonisub *.MOV -d subs -l en --strict-lang # English only, into ./subs
sonisub clip.MP4 -c "Nairobi, Maasai, UAT, QA"   # context terms improve recognition
sonisub clip.MP4 -t srt,premiere          # also clip.premiere.json for Premiere Pro's Text panel
sonisub . -t premiere                     # only the Premiere transcript; saved .soniox.json files are reused
sonisub clip.MP4 -t srt,vtt,ass           # also clip.vtt (WebVTT) and clip.ass (a style per speaker)
sonisub clip.MP4 -t ass --karaoke         # each word lights up as it is spoken
sonisub clip.MP4 -t srt,sbv               # also clip.sbv for YouTube Studio
sonisub clip.MP4 -t lrc                   # clip.lrc for karaoke players and music apps
sonisub clip.MP4 -t srt,transcript        # also clip.txt, a plain text transcript to read and search
sonisub render clip.capt -t adr --fps 29.97  # a DaVinci Resolve Fairlight ADR cue list
sonisub clip.MP4 -t srt,capt              # also clip.capt, the whole transcript as small text
sonisub render clip.capt -t ytt           # YouTube: word by word, like its own captions
sonisub render clip.capt -t vtt,premiere  # other formats from a CAPT file or saved words, no Soniox
sonisub clip.MP4 --no-json                # don't keep clip.soniox.json
sonisub clip.MP4 -u                       # no length limit: one cue per sentence
sonisub clip.MP4 -s                       # "Speaker 1: ..." when the speaker changes
sonisub clip.MP4 --speakers-every         # "Speaker 1: ..." on every subtitle
sonisub clip.MP4 --speaker-names Eugene,Sasha
sonisub tracks clip.MP4                   # the audio tracks: number, language, loudness, name
sonisub clip.MP4 --audio-track 2          # transcribe the second audio track
sonisub clip.MP4 --audio-track all -s     # every track, a speaker each: "Track 2 (Anna lav): ..."
sonisub clip.soniox.json -f --max-line 32 # re-cut subtitles from a saved transcript, no API call
sonisub purge                             # list leftovers in the Soniox account (--yes deletes)
sonisub usage                             # what Soniox cost: last 30 days, today, price per hour
sonisub languages                         # language codes -l takes, as Soniox reports them
```

## Folders

A folder means all media files in it (mp4, mov, m4v, mkv, webm, m4a, mp3, wav, flac, ogg, opus, aac), sorted
by name; `-r` adds subfolders, `-F` filters names (`*.MP4`, `DJI_2025080?_*`, or plain text contained in the
name; repeatable, case-insensitive). Hidden and `._` files are ignored. With `-d` the subfolder structure is
kept under the output folder.

Before anything is uploaded, sonisub reads the headers and shows the plan:

```
165 file(s):
   157  to transcribe: 4:03:41 audio, ≈ $0.41 (at $0.10/h)
     4  no audio track
     4  .srt exists, skipped (--force to redo)
```

`-n` / `--dry-run` also lists every file and stops there. While running, one bar tracks the whole batch by
audio length (files sent, minutes done, cost so far, `eta ~4 min`), with the current file's stages under it;
Soniox gives no percentage, so transcribing shows `~60% (est.)` below 95% until done. Each finished file leaves one line:
`✓` subtitled, `·` skipped, `∅` no speech, `–` no audio, `✗` error; several files end with a summary. After
Ctrl+C the summary says what finished, what did not, and what was removed (the temp audio and the Soniox uploads).

`-q` / `--quiet`, or output that is not a terminal (a pipe, CI), draws no bars: only the result lines and the summary.

## Several audio tracks

Without options sonisub takes the file's default audio track; if that one is silent, the loudest of the others, and
says so. `sonisub tracks clip.MP4` lists what there is:

```
clip.MP4
  1  aac  2 ch  eng  12:04  -21 dB  Anna lav (default)
  2  aac  1 ch  eng  12:04  -23 dB  Bob lav
  3  aac  2 ch  -    12:04  silent
```

`--audio-track 2` transcribes that track, `--audio-track 1,2` or `--audio-track all` several into one transcript,
the speakers named by track ("Track 1 (Anna lav)"; with two voices on it, "Track 1 (Anna lav) - speaker 2").

- `--speaker-names Anna,Bob` names the tracks: the first name is the first track's in the file (silent ones count), whoever
  speaks first and however many voices are on it.
- Each track is sent and paid for on its own, so the plan with the cost comes first; silent tracks are not sent. If
  one track fails, the finished ones wait in `clip.soniox.partial.json` for the next run, which does not pay for them again.
- Speech that two microphones heard is kept once, from the track where it was recognised with more confidence;
  `--keep-duplicates` keeps both, for free from what is saved: `sonisub clip.soniox.json -f --keep-duplicates`. Words the second microphone misheard are not the same words, so they stay.
- `--split-channels` treats the channels of a stereo track like tracks: for two microphones recorded left and right.
- A CAPT file keeps the tracks (`tracks:1,2`) and where each speaker came from (`speaker:2 name:"Track 2 (Bob lav)" track:2`),
  also through `sonisub render`, where `--speaker-names` names the tracks too.
- sonisub reads the names of tracks from MP4 and MOV files itself; for other files it needs `ffmpeg`.
- A saved `clip.soniox.json` of other tracks than you ask for is not used: `--force` transcribes again.

## Premiere Pro transcript

`-t premiere` writes `clip.premiere.json` in Adobe's transcript format
([schema](https://github.com/AdobeDocs/uxp-premiere-pro-samples/blob/main/sample-panels/premiere-api/assets/transcript_format_spec.json)):
every word with its time and confidence, sentence ends, speakers, language. In Premiere Pro (25.6+) it
replaces Premiere's own transcription for that clip — text-based editing, captions and search then work on the
Soniox text:

1. Open the clip in the Source Monitor.
2. Window > Text > Transcript, `…` menu > Import > Import Static Transcript, pick `clip.premiere.json`.

Premiere does not pick the file up by itself when the media is imported: transcripts live inside the `.prproj`.
To import many clips at once use the panel in [`premiere-plugin/`](premiere-plugin/README.md): select clips
or bins, press **Import transcripts**.

- A segment (paragraph in the Transcript panel) is one speaker and one language; silence longer than `--gap`
  starts a new one. Speakers are "Speaker N" or `--speaker-names`.
- Languages are mapped to Premiere's codes (`en` → `en-us`, `ru` → `ru-ru`, `pt` → `pt-br`, `zh` → `cmn-hans`...);
  a language Premiere doesn't know becomes `??-??`. Without language identification the first `-l` hint is used.
- Hesitations like "um", "uh", "эм" are tagged as fillers, so Premiere can remove them.
- Only missing outputs are written: `-t srt,premiere` on a folder that already has `.srt` and `.soniox.json`
  files adds the Premiere transcripts for free and leaves hand-edited `.srt` alone.

## WebVTT and ASS

`-t vtt` and `-t ass` write the same cues as the `.srt`. In `clip.ass` every speaker has a style of their own
(`Speaker 1`, or the name from `--speaker-names`) with its own text colour (white, yellow, cyan, green, pink,
orange, violet, red, then repeating), black outline, bottom centre. Every line names its speaker, so in Aegisub
you restyle or rename a person in one place. Without diarization all lines use the `Default` style. `--karaoke` adds word-by-word
highlight (`\k`).

## Other formats

`-t sbv` writes YouTube's SBV (`clip.sbv`), the same cues as the `.srt`, for YouTube Studio's subtitle upload.

`-t lrc` writes Enhanced LRC (`clip.lrc`): a line per cue with a time before every word, for karaoke players and music apps.

`-t transcript` (or `-t text`, `-t txt`) writes a plain text transcript (`clip.txt`): a paragraph per speaker turn, headed by
the name and the time, a new paragraph after a pause of over 5 s, at the first sentence end after a minute, or after two minutes
without one; sounds and voices a CAPT file marks as labels in
English or Russian (`--labels en|ru`; by default the transcript's language).

`-t ttml` writes TTML / IMSC 1.1 Text (`clip.ttml`), what broadcasters and streaming services ask for: speakers as
agents, places as regions (a rectangle exactly), italic and languages. For a delivery spec that counts characters a
line, add `-w --max-line 42`.

`-t adr` writes a DaVinci Resolve Fairlight ADR cue list (`clip.adr.csv`; Fairlight page > ADR > List > Import Cue
List): a row per breath of speech, joined per speaker, with the speaker's own sounds and voices as directions
(`--labels en|ru`); `--fps 23.976|24|25|29.97|30|50|59.94|60` and `--timeline-start 01:00:00:00` (where the clip
starts on the timeline, non-drop frame) match the timeline.

`-t ytt` writes YTT, YouTube's own timed text (`clip.ytt`, also called srv3): a time for every word, so YouTube can
show an uploaded subtitle word by word like its own captions, plus places and italic. Upload it in YouTube Studio as
a subtitle file.

`sonisub render` makes the same files without Soniox: from a CAPT file (`-t capt` writes `clip.capt`, the whole
transcript as small text you can read and edit, see [the CAPT format](https://github.com/Zelenov/capt-rust/blob/main/docs/capt.md)), or from words saved as JSON
(`[{"text": "Hello,", "start": 120, "end": 480, "speaker": "1"}, ...]`, times in milliseconds). It takes `-t`, `-o`,
`-f` and the layout options.

## How subtitles are cut

- A cue never mixes speakers and never runs past the end of a sentence (`Dr.`, `e.g.`, `3.5`, `...` are not ends).
- A sentence that doesn't fit (`--max-line` × `--max-lines`, `--max-duration`) is cut at punctuation
  (`, ; : — ... (`) first. Only a piece that still doesn't fit is cut at a pause, and only if that fails too,
  between words. Lines inside a cue break by the same preference.
- Silence longer than `--gap` always ends a cue; a sentence's short tail after such a pause stays with it.
- A cue is one line of up to `--max-line` × `--max-lines` characters (100 by default); `-w` / `--wrap`
  breaks it into up to `--max-lines` lines of `--max-line` characters instead.
- `-u` / `--max-line 0 --max-duration 0`: no limits, every cue is one whole sentence on one line.

## Nothing to transcribe

- Empty file, empty or foreign JSON: an error.
- No audio track, or a track without samples: reported as "no audio", not an error, nothing uploaded.
- Digital silence: detected locally, nothing uploaded, no `.srt`.
- Soniox finds no words: no `.srt`; the empty transcript is kept as `clip.soniox.json` — a marker.
- Any `clip.soniox.json` next to the output is used instead of calling Soniox again (`--force` re-transcribes),
  so a file is never paid for twice, with or without speech.

## Spending

After a run that sent audio to Soniox: `this run: 3:31 audio, $0.0057`, the exact cost from the Soniox usage
logs (each run tags its requests with a `client_reference_id`), or an estimate at your recent price if the
logs are late. `sonisub usage [--days N]` sums up to 91 days per model. Soniox has no API for the remaining
balance; see the console for that.

## Errors

Every processed file gets a line in `sonisub.log` next to it (`--log` to change): `OK -> out.srt` or `ERROR ...`
with the Soniox `error_type`, message and `request_id`.

Balance, budget and auth problems (`organization_balance_exhausted`, `*_monthly_budget_exhausted`,
`unauthenticated`, HTTP 401/402/403) stop the batch — the remaining files would fail the same way.
Network errors, 429 and 5xx are retried with backoff.

Exit codes: `0` ok, `1` some files failed, `2` fatal (key/balance/usage), `130` interrupted.

## As a library

```toml
sonisub = { version = "0.10", default-features = false }
```

Subtitle formats live in the [`captions`](https://crates.io/crates/captions) crate ([capt-rust](https://github.com/Zelenov/capt-rust)), re-exported as `sonisub::captions`:
`soniox::words(&transcript)` gives the words, `captions::vtt::build(&words, &layout)` and the others lay them out.
`soniox::capt(&transcript)` makes a CAPT file (`captions::capt::Doc`; `write`, `parse`, `to_words`).

`premiere::to_srt(&json, &layout)` turns a `clip.premiere.json` back into SRT text and the cue count
(`None` when it is not a Premiere transcript). Tested on transcripts sonisub wrote; transcripts from
other tools are read on a best-effort basis.

`default-features = false` drops the `cli` feature (the binary, `clap`, `ctrlc`). Per file:
`job::process(input, output, &Options { cancel: token.clone(), .. }, Some(&Client::new(soniox::DEFAULT_BASE, key)?.with_cancel(token)))`.
Cancelling the token stops extraction, upload, retries and polling within a fraction of a second, with the
error `cancel::Cancelled`; what was created on Soniox is still deleted. Requests other than uploads time out
after 60 s and are retried. Failed remote deletes are logged with the `log` crate and counted by
`Client::failed_deletes`. `reqwest::blocking::Client` must not be created or dropped on an async runtime
thread, so create the `Client` where the job runs. On Windows, ffmpeg and ffprobe run without a console window.

To choose audio tracks, set `Options::audio_tracks` (`tracks::Choice`); `tracks::list` tells what a file has and
`tracks::measure` also how loud it is.

To show progress without a console, set `Options::on_progress` to `progress::Callback::new(|p| ..)`. Each
`Progress` names the stage (extracting, uploading, transcribing, downloading, writing), how far it is, and
`overall` for one bar (extract 15 %, upload 15 %, transcribe 60 %, download 5 %, write 5 %). While Soniox
transcribes, the fraction is an estimate from the audio length that stops at 95 % until Soniox is done; nothing
goes backwards. `fraction: None`: the media's length is not known yet, show a busy bar. `remaining: None` while
transcribing: the estimate has run out, say "finishing". The callback runs on the job's threads: send the value
over a channel to your UI.

### In the browser

The same formats in web pages and Node: [`captions-wasm`](https://github.com/Zelenov/capt-rust/blob/main/captions-wasm/README.md),
from [capt-rust](https://github.com/Zelenov/capt-rust), gives byte for byte what `sonisub render` writes.

Code layout, tests, building and releases: [docs/development.md](docs/development.md).

## License

MIT, see [LICENSE](LICENSE).

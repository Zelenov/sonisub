//! Files with several audio tracks (made by `scripts/make-track-fixtures.sh`): listing them, choosing, and one
//! transcript of several, against a scripted Soniox.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{MockSoniox, ok_route, soniox_error};
use indicatif::ProgressBar;
use serde_json::{Value, json};
use sonisub::audio::Backend;
use sonisub::batch::{self, Action, Item, Totals};
use sonisub::cancel::CancelToken;
use sonisub::job::{self, Format, Options, Outcome};
use sonisub::soniox::Client;
use sonisub::tracks::{self, Choice, State};

/// Every backend this machine has.
fn backends() -> Vec<Backend> {
    if which::which("ffmpeg").is_err() {
        eprintln!("ffmpeg not on PATH: only the built-in decoder is tested");
        return vec![Backend::Native];
    }
    vec![Backend::Native, Backend::Ffmpeg]
}

/// A transcript of words `(text, start, end, confidence)` by one speaker.
fn transcript(id: &str, words: &[(&str, u64, u64, f64)]) -> Value {
    let tokens: Vec<Value> = words
        .iter()
        .map(|(text, start, end, confidence)| {
            json!({"text": format!(" {text}"), "start_ms": start, "end_ms": end, "speaker": "1",
                   "language": "en", "confidence": confidence})
        })
        .collect();
    json!({"id": id, "text": "", "tokens": tokens})
}

fn anna() -> Value {
    transcript("anna", &[("Hello", 100, 400, 0.9), ("Bob.", 450, 900, 0.9)])
}

fn bob() -> Value {
    transcript("bob", &[("Hi", 1000, 1200, 0.9), ("Anna.", 1250, 1600, 0.9)])
}

/// A Soniox that answers the first job with the first transcript, the second with the second...; a `None` is a
/// job whose creation fails.
fn soniox(transcripts: Vec<Option<Value>>) -> MockSoniox {
    MockSoniox::start(move |r, n| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v1/transcriptions") => match transcripts.get(n) {
            Some(Some(_)) => (201, json!({"id": format!("job{n}"), "status": "queued"})),
            _ => soniox_error(400, "invalid_request", "no"),
        },
        ("GET", p) if p.starts_with("/v1/transcriptions/job") => {
            let rest = p.trim_start_matches("/v1/transcriptions/job");
            let k: usize = rest.trim_end_matches("/transcript").parse().unwrap();
            if rest.ends_with("/transcript") {
                (200, transcripts[k].clone().unwrap())
            } else {
                (200, json!({"id": format!("job{k}"), "status": "completed"}))
            }
        }
        _ => ok_route(r, n, &Value::Null).unwrap(),
    })
}

fn jobs(mock: &MockSoniox) -> usize {
    mock.calls().iter().filter(|c| *c == "POST /v1/transcriptions").count()
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("tmp")).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn options(&self, tracks: Choice) -> Options {
        Options {
            temp_dir: Some(self.path("tmp")),
            poll: Duration::from_millis(10),
            audio: Backend::Native,
            audio_tracks: tracks,
            formats: vec![Format::Srt, Format::Capt],
            ..Options::default()
        }
    }

    fn run(&self, fixture: &str, opts: &Options, mock: &MockSoniox) -> anyhow::Result<Outcome> {
        let client = Client::new(&mock.url, "key").unwrap();
        job::process(&common::fixture(fixture), &self.path("clip.srt"), opts, Some(&client))
    }
}

fn used(out: &Outcome) -> Vec<(String, &'static str)> {
    let (Outcome::Written { tracks, .. } | Outcome::NoSpeech { tracks, .. }) = out else { panic!("{out:?}") };
    tracks
        .iter()
        .map(|t| {
            let state = match t.state {
                State::Sent(_) => "sent",
                State::Reused => "reused",
                State::Silent => "silent",
                _ => "unreadable",
            };
            (t.name.clone(), state)
        })
        .collect()
}

fn sent(name: &str) -> (String, &'static str) {
    (name.to_string(), "sent")
}

#[test]
fn both_decoders_list_the_same_tracks() {
    for backend in backends() {
        let t = tracks::list(&common::fixture("two-tracks.mp4"), backend).unwrap();
        let got: Vec<_> = t
            .iter()
            .map(|t| (t.number, t.title.as_deref().unwrap(), t.language.as_deref().unwrap(), t.default))
            .collect();
        assert_eq!(got, [(1, "Anna lav", "eng", true), (2, "Bob lav", "rus", false)], "{backend:?}");
        assert!(t.iter().all(|t| t.codec == "aac" && t.channels == Some(1)), "{backend:?} {t:?}");
        assert!(t[0].start_s < 0.05 && (t[1].start_s - 1.0).abs() < 0.05, "{backend:?} {t:?}");
        assert!((t[0].duration_s.unwrap() - 3.0).abs() < 0.1, "{backend:?} {t:?}");
        let mkv = tracks::list(&common::fixture("two-tracks.mkv"), backend).unwrap();
        let got: Vec<_> = mkv.iter().map(|t| (t.number, t.language.as_deref().unwrap(), t.default)).collect();
        assert_eq!(got, [(1, "eng", true), (2, "rus", false)], "{backend:?}");
        assert!(mkv.iter().all(|t| (t.duration_s.unwrap() - 3.0).abs() < 0.2), "{backend:?} {mkv:?}");
        assert!(tracks::list(&common::fixture("noaudio.mp4"), backend).unwrap().is_empty());
    }
}

#[test]
fn both_decoders_measure_the_same_levels() {
    let mut loudest = Vec::new();
    for backend in backends() {
        let input = common::fixture("silent-default.mp4");
        let t = tracks::measure(&input, backend, &ProgressBar::hidden(), &CancelToken::new()).unwrap();
        let levels: Vec<_> = t.iter().map(|t| t.level.unwrap()).collect();
        assert_eq!(levels.iter().map(|l| l.is_silent()).collect::<Vec<_>>(), [true, false, false], "{backend:?}");
        assert!(levels[2].db() > levels[1].db() + 20.0, "{backend:?} {levels:?}");
        loudest.push(levels[2].db());
    }
    assert!(loudest.iter().all(|db| (db - loudest[0]).abs() < 1.0), "{loudest:?}");
}

#[test]
fn two_tracks_become_one_transcript_with_two_named_speakers() {
    for backend in backends() {
        let d = Dir::new();
        let mock = soniox(vec![Some(anna()), Some(bob())]);
        let mut opts = Options { audio: backend, ..d.options(Choice::All) };
        opts.formats.push(Format::Ass);
        opts.layout.speaker_labels = true;
        let out = d.run("two-tracks.mp4", &opts, &mock).unwrap();
        assert_eq!(used(&out), [sent("Track 1 (Anna lav)"), sent("Track 2 (Bob lav)")]);
        assert_eq!((jobs(&mock), out.uploads()), (2, 2));
        assert!((out.uploaded_s().unwrap() - 5.0).abs() < 0.2, "{out:?}");

        // Bob's track starts 978 ms into the file, so do his words (on CAPT's 10 ms grid).
        assert_eq!(
            d.read("clip.srt"),
            "1\n00:00:00,100 --> 00:00:00,900\nTrack 1 (Anna lav): Hello Bob.\n\n\
             2\n00:00:01,980 --> 00:00:02,580\nTrack 2 (Bob lav): Hi Anna.\n\n",
            "{backend:?}"
        );
        let capt = d.read("clip.capt");
        assert!(capt.contains("speaker:1 name:\"Track 1 (Anna lav)\" track:1"), "{capt}");
        assert!(capt.contains("speaker:2 name:\"Track 2 (Bob lav)\" track:2"), "{capt}");
        assert!(d.read("clip.ass").contains("Track 2 (Bob lav)"));
        assert!(!d.path("clip.soniox.partial.json").exists());
        assert_eq!(std::fs::read_dir(d.path("tmp")).unwrap().count(), 0, "temp audio left");

        // Another format later, without saying the tracks again: free.
        opts.formats = vec![Format::Vtt];
        opts.audio_tracks = Choice::Default;
        let again = d.run("two-tracks.mp4", &opts, &mock).unwrap();
        assert!(matches!(again, Outcome::Written { cached: true, cues: 2, .. }), "{again:?}");
        assert_eq!(jobs(&mock), 2);
    }
}

#[test]
fn names_given_by_the_user_win_over_the_tracks() {
    let d = Dir::new();
    let mut opts = d.options(Choice::All);
    opts.layout.speaker_labels = true;
    opts.layout.speaker_names = vec!["Anna".into()];
    d.run("two-tracks.mp4", &opts, &soniox(vec![Some(anna()), Some(bob())])).unwrap();
    let srt = d.read("clip.srt");
    assert!(srt.contains("\nAnna: Hello") && srt.contains("\nTrack 2 (Bob lav): Hi"), "{srt}");
}

#[test]
fn one_chosen_track_gives_only_that_track() {
    let d = Dir::new();
    let mock = soniox(vec![Some(bob())]);
    let out = d.run("two-tracks.mp4", &d.options(Choice::Numbers(vec![2])), &mock).unwrap();
    assert_eq!(used(&out), [sent("Track 2 (Bob lav)")]);
    assert_eq!(jobs(&mock), 1);
    let capt = d.read("clip.capt");
    assert!(capt.contains("speaker:1 track:2\n"), "a voice, not a track, has no name: {capt}");
    assert!(!capt.contains("Hello"));
}

#[test]
fn a_silent_default_track_gives_way_to_the_loudest_one() {
    for backend in backends() {
        let d = Dir::new();
        let mock = soniox(vec![Some(anna())]);
        let opts = Options { audio: backend, ..d.options(Choice::Default) };
        let out = d.run("silent-default.mp4", &opts, &mock).unwrap();
        assert_eq!(used(&out), [("Track 1".to_string(), "silent"), sent("Track 3")], "{backend:?}");
        assert_eq!((jobs(&mock), out.uploads()), (1, 1));
        assert!(d.read("clip.srt").contains("Hello Bob."));
    }
    let mock = soniox(vec![Some(anna())]);
    // Also when channels are split.
    let d = Dir::new();
    let mock2 = soniox(vec![Some(anna())]);
    let split = Options { split_channels: true, ..d.options(Choice::Default) };
    let out = d.run("silent-stereo-default.mp4", &split, &mock2).unwrap();
    assert_eq!(used(&out), [("Track 1".to_string(), "silent"), sent("Track 2")]);
    // The same command for another format takes that transcript.
    let vtt = Options { formats: vec![Format::Vtt], ..split };
    let out = d.run("silent-stereo-default.mp4", &vtt, &mock2).unwrap();
    assert!(matches!(out, Outcome::Written { cached: true, .. }), "{out:?}");
    // Asked for by number, a silent track stays a silent track.
    let d = Dir::new();
    let out = d.run("silent-default.mp4", &d.options(Choice::Numbers(vec![1])), &mock).unwrap();
    assert!(matches!(out, Outcome::NoSpeech { uploaded_s: None, .. }), "{out:?}");
    assert_eq!(jobs(&mock), 0);
}

#[test]
fn silent_tracks_are_never_sent() {
    let d = Dir::new();
    let mock = soniox(vec![Some(transcript("noise", &[])), Some(anna())]);
    let out = d.run("silent-default.mp4", &d.options(Choice::All), &mock).unwrap();
    assert_eq!(used(&out), [("Track 1".to_string(), "silent"), sent("Track 2"), sent("Track 3")]);
    assert_eq!(jobs(&mock), 2);
    assert!(d.read("clip.capt").contains("speaker:1 name:\"Track 3\" track:3"));
}

/// Which of the first three seconds have sound in a 16 kHz mono FLAC file.
fn seconds(path: &Path) -> Vec<bool> {
    let samples = common::read_flac(path).2;
    samples.chunks(16_000).take(3).map(|s| s[2000..14_000].iter().any(|v| v.abs() > 0.05)).collect()
}

#[test]
fn split_channels_are_sent_one_by_one() {
    for backend in backends() {
        let d = Dir::new();
        let mock = soniox(vec![Some(anna()), Some(bob())]);
        let mut opts = Options { audio: backend, split_channels: true, ..d.options(Choice::Default) };
        opts.keep_audio = true;
        let out = d.run("dual-mono.m4a", &opts, &mock).unwrap();
        assert_eq!(used(&out), [sent("Track 1 left"), sent("Track 1 right")]);
        let capt = d.read("clip.capt");
        assert!(capt.contains("speaker:2 name:\"Track 1 right\" track:1 channel:2"), "{capt}");
        // Left sounds in the first second, right in the last.
        let kept = std::fs::read_dir(d.path("tmp")).unwrap().next().unwrap().unwrap().path();
        assert_eq!(seconds(&kept.join("1.1.flac")), [true, false, false], "{backend:?}");
        assert_eq!(seconds(&kept.join("1.2.flac")), [false, false, true], "{backend:?}");
    }
}

#[test]
fn speech_on_both_tracks_is_kept_once_unless_asked_for() {
    // Bob's microphone hears Anna too, less well (his track starts 978 ms later).
    let bobs = || Some(transcript("bob", &[("Bob.", 20, 60, 0.4), ("Fine.", 1400, 1700, 0.9)]));
    let long = || Some(transcript("anna", &[("Hello", 700, 950, 0.9), ("Bob.", 1000, 1300, 0.9)]));
    let d = Dir::new();
    let mut opts = d.options(Choice::All);
    d.run("two-tracks.mp4", &opts, &soniox(vec![long(), bobs()])).unwrap();
    let srt = d.read("clip.srt");
    assert_eq!((srt.matches("Bob.").count(), srt.matches("Fine.").count()), (1, 1), "{srt}");
    // The copy is not lost: the saved transcript gives it back, free.
    opts.keep_duplicates = true;
    std::fs::remove_file(d.path("clip.srt")).unwrap();
    let out = job::process(&common::fixture("two-tracks.mp4"), &d.path("clip.srt"), &opts, None).unwrap();
    assert!(matches!(out, Outcome::Written { cached: true, .. }), "{out:?}");
    assert_eq!(d.read("clip.srt").matches("Bob.").count(), 2);
}

#[test]
fn a_file_with_one_track_gives_the_same_whatever_is_asked() {
    let outputs = |tracks: Choice| {
        let d = Dir::new();
        let opts = d.options(tracks);
        let out = d.run("dialog.mp4", &opts, &MockSoniox::happy(common::transcript())).unwrap();
        assert!(used(&out).is_empty(), "{out:?}");
        ["clip.srt", "clip.capt", "clip.soniox.json"].map(|f| d.read(f))
    };
    let default = outputs(Choice::Default);
    assert_eq!(common::normalize(&default[0]), common::golden_srt());
    assert_eq!(outputs(Choice::All), default);
    assert_eq!(outputs(Choice::Numbers(vec![1])), default);
}

#[test]
fn a_track_already_paid_for_is_not_sent_again_after_a_failure() {
    let d = Dir::new();
    let opts = d.options(Choice::All);
    let failing = soniox(vec![Some(anna()), None]);
    let err = format!("{:#}", d.run("two-tracks.mp4", &opts, &failing).unwrap_err());
    assert!(err.starts_with("Track 2 (Bob lav) (the tracks finished before it are kept"), "{err}");
    assert!(d.path("clip.soniox.partial.json").exists() && !d.path("clip.soniox.json").exists());
    assert!(!d.read("clip.soniox.partial.json").contains("key"));
    assert_eq!(std::fs::read_dir(d.path("tmp")).unwrap().count(), 0, "temp audio left");

    // The plan counts only what is still to pay.
    let left = batch::plan(&[item(&d, "two-tracks.mp4")], &opts).remove(0);
    assert_eq!(left.uploads, 1);
    assert!(matches!(left.action, Action::Transcribe { audio_s: Some(s) } if (s - 2.0).abs() < 0.2), "{left:?}");

    // Also with --no-json, which the plan must not promise otherwise.
    let no_json = Options { keep_json: false, ..opts.clone() };
    assert_eq!(batch::plan(&[item(&d, "two-tracks.mp4")], &no_json)[0].uploads, 1);
    let mock = soniox(vec![None]);
    d.run("two-tracks.mp4", &no_json, &mock).unwrap_err();
    assert_eq!(jobs(&mock), 1, "only the second track is tried");

    // With other settings the finished track is not the one wanted.
    let other = Options { languages: vec!["de".into()], ..opts.clone() };
    let mock = soniox(vec![None]);
    d.run("two-tracks.mp4", &other, &mock).unwrap_err();

    let mock = soniox(vec![Some(bob())]);
    let out = d.run("two-tracks.mp4", &opts, &mock).unwrap();
    assert_eq!(used(&out), [("Track 1 (Anna lav)".to_string(), "reused"), sent("Track 2 (Bob lav)")]);
    assert_eq!((jobs(&mock), out.uploads()), (1, 1));
    assert!((out.uploaded_s().unwrap() - 2.0).abs() < 0.2, "only what this run sent: {out:?}");
    let srt = d.read("clip.srt");
    assert!(srt.contains("Hello Bob.") && srt.contains("Hi Anna."), "{srt}");
    assert!(!d.path("clip.soniox.partial.json").exists());
}

#[test]
fn a_saved_transcript_of_another_track_is_not_passed_off_as_the_one_asked_for() {
    let d = Dir::new();
    d.run("two-tracks.mp4", &d.options(Choice::Default), &soniox(vec![Some(anna())])).unwrap();
    let mock = soniox(vec![Some(bob())]);
    let opts = d.options(Choice::Numbers(vec![2]));
    // Also while the subtitles exist: they are of track 1, so this is not "done already".
    let err = format!("{:#}", d.run("two-tracks.mp4", &opts, &mock).unwrap_err());
    assert!(err.contains("audio track 1"), "{err}");
    let planned = &batch::plan(&[item(&d, "two-tracks.mp4")], &opts)[0];
    assert!(matches!(&planned.action, Action::Impossible { .. }), "{planned:?}");
    std::fs::remove_file(d.path("clip.srt")).unwrap();
    let err = format!("{:#}", d.run("two-tracks.mp4", &opts, &mock).unwrap_err());
    assert!(err.contains("audio track 1") && err.contains("--force"), "{err}");
    assert_eq!(jobs(&mock), 0);
    // The plan says so before the run.
    let planned = &batch::plan(&[item(&d, "two-tracks.mp4")], &opts)[0];
    assert!(matches!(&planned.action, Action::Impossible { reason } if reason.contains("--force")), "{planned:?}");
    // The track it is of is fine.
    let same = d.run("two-tracks.mp4", &d.options(Choice::Numbers(vec![1])), &mock).unwrap();
    assert!(matches!(same, Outcome::Written { cached: true, .. }), "{same:?}");
    let forced = Options { force: true, ..opts };
    d.run("two-tracks.mp4", &forced, &mock).unwrap();
    assert!(d.read("clip.srt").contains("Hi Anna."));
}

fn item(d: &Dir, fixture: &str) -> Item {
    Item { input: common::fixture(fixture), output: d.path("clip.srt"), name: fixture.into() }
}

#[test]
fn the_plan_counts_every_track_that_will_be_paid_for() {
    let d = Dir::new();
    let items = [item(&d, "two-tracks.mp4"), item(&d, "dialog.mp4"), item(&d, "noaudio.mp4")];
    let plan = |tracks| Totals::of(&batch::plan(&items, &d.options(tracks)));
    let all = plan(Choice::All);
    assert_eq!((all.transcribe, all.uploads, all.no_audio, all.impossible), (2, 3, 1, 0));
    assert!((all.audio_s - (3.0 + 2.0 + 29.25)).abs() < 0.3, "{all:?}");
    let default = plan(Choice::Default);
    assert_eq!((default.transcribe, default.uploads), (2, 2));
    let second = plan(Choice::Numbers(vec![2]));
    assert_eq!((second.transcribe, second.uploads, second.impossible), (1, 1, 1), "dialog.mp4 has one track");
}

#[test]
fn a_track_the_file_does_not_have_is_an_error_before_anything_is_sent() {
    let d = Dir::new();
    let mock = soniox(vec![]);
    let err = d.run("two-tracks.mp4", &d.options(Choice::Numbers(vec![1, 5])), &mock).unwrap_err();
    assert!(format!("{err:#}").contains("no audio track 5: the file has 2"), "{err:#}");
    assert!(mock.calls().is_empty());
    let out = d.run("noaudio.mp4", &d.options(Choice::All), &mock).unwrap();
    assert!(matches!(out, Outcome::NoAudio { .. }), "{out:?}");
}

#[test]
fn a_matroska_track_that_starts_later_is_in_its_place_with_every_decoder() {
    for backend in backends().into_iter().chain([Backend::Auto]) {
        let d = Dir::new();
        let opts = Options { audio: backend, ..d.options(Choice::All) };
        d.run("two-tracks.mkv", &opts, &soniox(vec![Some(anna()), Some(bob())])).unwrap();
        let srt = d.read("clip.srt");
        assert!(
            srt.contains("00:00:00,100 --> ") && (srt.contains("00:00:01,9") || srt.contains("00:00:02,0")),
            "{srt}"
        );
        let names = d.read("clip.capt");
        // The built-in decoder alone does not know a Matroska track's name.
        let bob =
            if backends().len() < 2 || backend == Backend::Native { "Track 2 (rus)" } else { "Track 2 (Bob lav)" };
        assert!(names.contains(bob), "{backend:?} {names}");
    }
}

/// `silent-default.mp4` with a second track of a codec nobody knows, like the iPhone's spatial audio.
fn with_unknown_codec(d: &Dir) -> PathBuf {
    let mut bytes = std::fs::read(common::fixture("silent-default.mp4")).unwrap();
    let at: Vec<usize> = (0..bytes.len() - 8).filter(|i| &bytes[*i..*i + 4] == b"stsd").collect();
    assert_eq!(at.len(), 3);
    // stsd, version, count, size of the entry, its codec.
    let codec = at[1] + 16;
    assert_eq!(&bytes[codec..codec + 4], b"mp4a");
    bytes[codec..codec + 4].copy_from_slice(b"xxxx");
    let path = d.path("phone.mp4");
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn a_track_nobody_can_decode_is_left_out_of_all_and_is_an_error_by_number() {
    let d = Dir::new();
    let input = with_unknown_codec(&d);
    let mock = soniox(vec![Some(anna())]);
    let client = Client::new(&mock.url, "key").unwrap();
    let run = |c| job::process(&input, &d.path("clip.srt"), &d.options(c), Some(&client));

    let listed = tracks::measure(&input, Backend::Native, &ProgressBar::hidden(), &CancelToken::new()).unwrap();
    assert_eq!(
        listed.iter().map(|t| (t.number, t.level.is_some())).collect::<Vec<_>>(),
        [(1, true), (2, false), (3, true)]
    );
    assert_eq!(listed[1].codec, "xxxx");

    for numbers in [vec![2], vec![2, 3]] {
        let err = format!("{:#}", run(Choice::Numbers(numbers)).unwrap_err());
        assert!(err.starts_with("Track 2: "), "{err}");
    }
    assert_eq!(jobs(&mock), 0, "nothing is paid for");

    let out = run(Choice::All).unwrap();
    let expect = [("Track 1".to_string(), "silent"), ("Track 2".to_string(), "unreadable"), sent("Track 3")];
    assert_eq!(used(&out), expect);
    assert!(d.read("clip.capt").contains("name:\"Track 3\" track:3"));
}

#[test]
fn a_paid_track_waits_until_a_transcript_has_it() {
    let d = Dir::new();
    let all = d.options(Choice::All);
    d.run("two-tracks.mp4", &all, &soniox(vec![Some(anna()), None])).unwrap_err();
    // The missing one alone: the finished one is not in this transcript, so it stays.
    d.run("two-tracks.mp4", &d.options(Choice::Numbers(vec![2])), &soniox(vec![Some(bob())])).unwrap();
    assert!(d.path("clip.soniox.partial.json").exists());
    // --force transcribes again what a transcript has (track 2), not what has only been paid for (track 1).
    let mock = soniox(vec![Some(bob())]);
    let out = d.run("two-tracks.mp4", &Options { force: true, ..all }, &mock).unwrap();
    assert_eq!(used(&out), [("Track 1 (Anna lav)".to_string(), "reused"), sent("Track 2 (Bob lav)")]);
    assert_eq!((jobs(&mock), out.uploads()), (1, 1));
    assert!(d.read("clip.srt").contains("Hello Bob.") && d.read("clip.srt").contains("Hi Anna."));
    assert!(!d.path("clip.soniox.partial.json").exists());
}

#[test]
fn a_plain_run_uses_the_default_track_that_is_paid_for() {
    let d = Dir::new();
    d.run("two-tracks.mp4", &d.options(Choice::All), &soniox(vec![Some(anna()), None])).unwrap_err();
    let mock = soniox(vec![]);
    let out = d.run("two-tracks.mp4", &d.options(Choice::Default), &mock).unwrap();
    assert_eq!((jobs(&mock), out.uploads()), (0, 0));
    assert!(d.read("clip.srt").contains("Hello Bob."));
    assert!(!d.path("clip.soniox.partial.json").exists());
}

#[test]
fn paid_tracks_of_other_settings_wait_side_by_side() {
    let d = Dir::new();
    let en = d.options(Choice::All);
    let de = Options { languages: vec!["de".into()], ..en.clone() };
    for opts in [&en, &de] {
        d.run("two-tracks.mp4", opts, &soniox(vec![Some(anna()), None])).unwrap_err();
    }
    let mock = soniox(vec![Some(bob())]);
    let out = d.run("two-tracks.mp4", &en, &mock).unwrap();
    assert_eq!((jobs(&mock), out.uploads()), (1, 1));
    assert!(d.path("clip.soniox.partial.json").exists(), "the other one is in no transcript yet");
}

#[test]
fn paid_tracks_are_kept_when_nothing_could_be_written() {
    let d = Dir::new();
    let opts = Options { keep_json: false, force: true, ..d.options(Choice::All) };
    std::fs::create_dir(d.path("clip.srt")).unwrap();
    d.run("two-tracks.mp4", &opts, &soniox(vec![Some(anna()), Some(bob())])).unwrap_err();
    std::fs::remove_dir(d.path("clip.srt")).unwrap();
    let mock = soniox(vec![]);
    d.run("two-tracks.mp4", &opts, &mock).unwrap();
    assert_eq!(jobs(&mock), 0);
    assert!(!d.path("clip.soniox.partial.json").exists() && !d.path("clip.soniox.json").exists());
}

#[test]
fn split_channels_over_existing_subtitles_is_not_done_already() {
    let d = Dir::new();
    d.run("dual-mono.m4a", &d.options(Choice::Default), &soniox(vec![Some(anna())])).unwrap();
    let split = Options { split_channels: true, ..d.options(Choice::Default) };
    let err = format!("{:#}", d.run("dual-mono.m4a", &split, &soniox(vec![])).unwrap_err());
    assert!(err.contains("--force"), "{err}");
}

#[test]
fn names_go_to_the_tracks_when_a_capt_file_is_rendered_too() {
    // Track 1 is silent, two voices are on track 2, one on track 3.
    let mut two = anna();
    two["tokens"][1]["speaker"] = json!("2");
    let d = Dir::new();
    let mut opts = d.options(Choice::All);
    opts.layout.speaker_labels = true;
    opts.layout.speaker_names = ["Cam", "Anna", "Bob"].map(String::from).to_vec();
    d.run("silent-default.mp4", &opts, &soniox(vec![Some(two.clone()), Some(bob())])).unwrap();
    let direct = d.read("clip.srt");
    for name in ["Anna - speaker 1: Hello", "Anna - speaker 2: Bob.", "Bob: Hi"] {
        assert!(direct.contains(name), "{name} missing in {direct}");
    }

    let d2 = Dir::new();
    let unnamed = d2.options(Choice::All);
    d2.run("silent-default.mp4", &unnamed, &soniox(vec![Some(two), Some(bob())])).unwrap();
    let capt = d2.read("clip.capt");
    assert!(capt.contains("\ntracks:1,2,3\n"), "{capt}");
    let targets = [(Format::Srt, d2.path("r.srt")), (Format::Capt, d2.path("r.capt"))];
    job::render_capt(&capt, "clip.capt", &targets, &opts.layout, &opts.outputs, None).unwrap();
    assert_eq!(d2.read("r.srt"), direct);
    assert!(d2.read("r.capt").contains("\ntracks:1,2,3\n"));
}

/// Two tracks of a codec only ffmpeg decodes; `flagged` is the one marked as default.
fn opus(d: &Dir, sources: [&str; 2], flagged: usize) -> PathBuf {
    let path = d.path("clip.mkv");
    let mut ffmpeg = std::process::Command::new(which::which("ffmpeg").unwrap());
    ffmpeg.args(["-loglevel", "error"]);
    for s in sources {
        ffmpeg.args(["-f", "lavfi", "-t", "2", "-i", s]);
    }
    ffmpeg.args(["-map", "0", "-map", "1", "-c:a", "libopus", "-disposition:a", "0"]);
    ffmpeg.args([format!("-disposition:a:{}", flagged - 1), "default".into()]).arg(&path);
    assert!(ffmpeg.status().unwrap().success());
    path
}

#[test]
fn the_default_track_is_the_one_ffmpeg_takes_when_only_ffmpeg_can_decode_it() {
    let has_opus = || {
        let out = std::process::Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).contains("libopus").then_some(())
    };
    if has_opus().is_none() {
        eprintln!("no ffmpeg with libopus, skipped");
        return;
    }
    let (tone, silence) = ("sine=f=440", "anullsrc=r=48000:cl=mono");
    let run = |d: &Dir, input: &Path, tracks: Choice, mock: &MockSoniox| {
        let opts = Options { audio: Backend::Auto, force: false, ..d.options(tracks) };
        let client = Client::new(&mock.url, "key").unwrap();
        job::process(input, &d.path("clip.srt"), &opts, Some(&client))
    };

    // Track 2 is the default: what a plain run saves is of track 2, not of track 1.
    let d = Dir::new();
    let input = opus(&d, ["sine=f=880", tone], 2);
    let listed = tracks::list(&input, Backend::Auto).unwrap();
    assert_eq!(listed.iter().map(|t| t.default).collect::<Vec<_>>(), [false, true]);
    let mock = soniox(vec![Some(anna())]);
    run(&d, &input, Choice::Default, &mock).unwrap();
    assert!(run(&d, &input, Choice::Numbers(vec![1]), &mock).is_err());
    run(&d, &input, Choice::Numbers(vec![2]), &mock).unwrap();
    assert_eq!(jobs(&mock), 1);

    // The default is silent: the first track is heard.
    let d = Dir::new();
    let input = opus(&d, [tone, silence], 2);
    let mock = soniox(vec![Some(anna())]);
    let out = run(&d, &input, Choice::Default, &mock).unwrap();
    assert_eq!(used(&out), [("Track 2".to_string(), "silent"), sent("Track 1")]);
}

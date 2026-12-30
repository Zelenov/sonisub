//! The command line as a user sees it, with stderr piped (not a terminal).

#![cfg(feature = "cli")]

mod common;

use std::process::{Command, Output};

use common::MockSoniox;

fn sonisub(args: &[&std::ffi::OsStr]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_sonisub"));
    c.args(args).env_remove("SONIOX_API_KEY");
    c
}

/// Runs `files` videos through a mock Soniox; the summary and result lines are on stderr.
fn run_with_mock(files: usize, extra: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockSoniox::happy(common::transcript());
    let mut inputs = Vec::new();
    for i in 0..files {
        let input = dir.path().join(format!("clip{i}.mp4"));
        std::fs::copy(common::fixture("dialog.mp4"), &input).unwrap();
        inputs.push(input);
    }
    let mut args: Vec<&std::ffi::OsStr> = inputs.iter().map(|p| p.as_os_str()).collect();
    let fixed = ["--api-key", "k", "--api-url", mock.url.as_str(), "--poll", "0.2"];
    for a in fixed.iter().chain(extra) {
        args.push(a.as_ref());
    }
    sonisub(&args).output().unwrap()
}

fn plain(out: &Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!err.contains('\x1b'), "escape codes: {err:?}");
    assert!(!err.contains('\r'), "redraws: {err:?}");
    err
}

#[test]
fn a_batch_without_a_terminal_leaves_only_plain_lines_and_a_summary() {
    for extra in [&[][..], &["--quiet"][..]] {
        let out = run_with_mock(2, extra);
        let err = plain(&out);
        assert!(out.status.success(), "{err}");
        assert!(err.contains("✓ clip0.mp4 — 10 cues"), "{err}");
        assert!(err.contains("✓ clip1.mp4 — 10 cues"), "{err}");
        assert_eq!(err.lines().filter(|l| l.starts_with("done: 2 processed")).count(), 1, "{err}");
    }
}

#[test]
fn one_file_without_a_terminal_is_plain_too() {
    for extra in [&[][..], &["-q"][..]] {
        let out = run_with_mock(1, extra);
        let err = plain(&out);
        assert!(out.status.success(), "{err}");
        assert!(err.contains("✓ clip0.mp4 — 10 cues"), "{err}");
    }
}

#[test]
fn saved_transcripts_need_no_key_and_print_plain_lines() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.soniox.json");
    let b = dir.path().join("b.soniox.json");
    std::fs::copy(common::fixture("dialog.soniox.json"), &a).unwrap();
    std::fs::copy(common::fixture("dialog.soniox.json"), &b).unwrap();
    let out = sonisub(&[a.as_os_str(), b.as_os_str()]).output().unwrap();
    let err = plain(&out);
    assert!(err.contains("done: 2 processed"), "{err}");
}

#[test]
fn render_writes_subtitles_from_saved_words() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("dialog.words.json");
    let words = sonisub::soniox::words(&common::transcript());
    std::fs::write(&input, serde_json::to_string(&words).unwrap()).unwrap();
    let render = |extra: &[&str]| {
        let mut args: Vec<&std::ffi::OsStr> =
            vec!["render".as_ref(), input.as_os_str(), "-t".as_ref(), "srt,vtt,ass".as_ref()];
        args.extend(extra.iter().map(std::ffi::OsStr::new));
        sonisub(&args).output().unwrap()
    };

    let out = render(&[]);
    let err = plain(&out);
    assert!(out.status.success(), "{err}");
    assert!(err.starts_with("✓ dialog.words.json — 10 cues -> "), "{err}");
    for (file, golden) in [("dialog.srt", "dialog.srt"), ("dialog.ass", "dialog.ass")] {
        let written = std::fs::read_to_string(dir.path().join(file)).unwrap();
        assert_eq!(common::normalize(&written), common::golden(golden), "{file}");
    }
    // Saved words are laid out as they are: no CAPT marks, so no <lang> in WebVTT.
    let vtt = std::fs::read_to_string(dir.path().join("dialog.vtt")).unwrap();
    let layout = sonisub::captions::Layout::default();
    assert_eq!(common::normalize(&vtt), sonisub::captions::vtt::build(&words, &layout).0);

    // A glued word and times off the 10 ms grid come out as given.
    let glued = dir.path().join("glued.words.json");
    std::fs::write(
        &glued,
        r#"[{"text":"Well,","start":1234,"end":1567},{"text":"finally—","start":1601,"end":1999},
            {"text":"and","start":2003,"end":2111,"glued":true},{"text":"here.","start":3005,"end":3333}]"#,
    )
    .unwrap();
    let out = sonisub(&["render".as_ref(), glued.as_os_str(), "-t".as_ref(), "srt".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let srt = std::fs::read_to_string(dir.path().join("glued.srt")).unwrap();
    assert_eq!(srt, "1\n00:00:01,234 --> 00:00:03,333\nWell, finally—and here.\n\n");

    let again = render(&[]);
    assert!(plain(&again).contains("skipped, .srt, .vtt, .ass exist (--force to redo)"));
    let forced = render(&["--force", "--karaoke"]);
    assert!(forced.status.success(), "{}", plain(&forced));
    let ass = std::fs::read_to_string(dir.path().join("dialog.ass")).unwrap();
    assert_eq!(common::normalize(&ass), common::golden("dialog.karaoke.ass"));
}

#[test]
fn render_rejects_what_is_not_words() {
    let dir = tempfile::tempdir().unwrap();
    for (name, body, says) in [
        ("t.soniox.json", r#"{"tokens": []}"#, "is neither a CAPT file nor a JSON list of words"),
        ("empty.json", "[]", "has no words"),
    ] {
        let input = dir.path().join(name);
        std::fs::write(&input, body).unwrap();
        let out = sonisub(&["render".as_ref(), input.as_os_str()]).output().unwrap();
        assert!(!out.status.success());
        assert!(plain(&out).contains(says), "{}", plain(&out));
    }
}

#[test]
fn a_saved_transcript_writes_capt_and_render_makes_the_other_formats_from_it() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("dialog.soniox.json");
    std::fs::copy(common::fixture("dialog.soniox.json"), &t).unwrap();
    let out = sonisub(&[t.as_os_str(), "-t".as_ref(), "capt".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let capt = dir.path().join("dialog.capt");
    assert_eq!(common::normalize(&std::fs::read_to_string(&capt).unwrap()), common::golden("dialog.capt"));

    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "srt,vtt,ass,premiere".as_ref()])
        .output()
        .unwrap();
    let err = plain(&out);
    assert!(out.status.success(), "{err}");
    assert!(err.starts_with("✓ dialog.capt — 10 cues -> "), "{err}");
    for file in ["dialog.srt", "dialog.vtt", "dialog.ass"] {
        let written = std::fs::read_to_string(dir.path().join(file)).unwrap();
        assert_eq!(common::normalize(&written), common::golden(file), "{file}");
    }
    let premiere: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("dialog.premiere.json")).unwrap()).unwrap();
    assert_eq!(premiere["speakers"], common::golden_json("dialog.premiere.json")["speakers"], "the same speaker ids");
}

#[test]
fn render_names_every_problem_of_a_capt_file() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("bad.capt");
    std::fs::write(&input, "CAPT 1\n\n00:00:01.000 --> 00:00:02.000\n{0}a{x}\n{0..9} lang:en\n").unwrap();
    let out = sonisub(&["render".as_ref(), input.as_os_str()]).output().unwrap();
    let err = plain(&out);
    assert!(!out.status.success());
    assert!(err.contains("is not a valid CAPT file"), "{err}");
    assert!(err.contains("line 4: a mark holds a time in hundredths, not “x”"), "{err}");
}

#[test]
fn speaker_names_go_into_capt_and_come_back_out_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("dialog.soniox.json");
    std::fs::copy(common::fixture("dialog.soniox.json"), &t).unwrap();
    let out =
        sonisub(&[t.as_os_str(), "-t".as_ref(), "capt".as_ref(), "--speaker-names".as_ref(), "Anna,Boris".as_ref()])
            .output()
            .unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let capt = dir.path().join("dialog.capt");
    let text = std::fs::read_to_string(&capt).unwrap();
    assert!(text.contains("speaker:1 name:Anna\nspeaker:2 name:Boris\nspeaker:3\n"), "{text}");

    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "srt,ass".as_ref(), "-s".as_ref()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let srt = std::fs::read_to_string(dir.path().join("dialog.srt")).unwrap();
    assert!(srt.contains("Anna: Hi, today"), "{srt}");
    let ass = std::fs::read_to_string(dir.path().join("dialog.ass")).unwrap();
    assert!(ass.contains("Style: Anna,") && ass.contains(",Boris,"), "{ass}");
}

#[test]
fn a_capt_file_of_sounds_only_has_nothing_to_write() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("intro.capt");
    std::fs::write(
        &capt,
        "CAPT 1

00:00:00.000 --> 00:00:04.000 sound:music
",
    )
    .unwrap();
    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "srt".as_ref()]).output().unwrap();
    assert!(!out.status.success());
    assert!(!dir.path().join("intro.srt").exists());
}

#[test]
fn render_writes_sbv() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("dialog.capt");
    std::fs::copy(common::fixture("dialog.capt"), &capt).unwrap();
    let out =
        sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "sbv".as_ref(), "-s".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let written = std::fs::read_to_string(dir.path().join("dialog.sbv")).unwrap();
    assert_eq!(common::normalize(&written), common::golden("dialog.sbv"));
}

#[test]
fn render_writes_lrc() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("dialog.capt");
    std::fs::copy(common::fixture("dialog.capt"), &capt).unwrap();
    let out =
        sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "lrc".as_ref(), "-s".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let written = std::fs::read_to_string(dir.path().join("dialog.lrc")).unwrap();
    assert_eq!(common::normalize(&written), common::golden("dialog.lrc"));
}
#[test]
fn render_writes_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("marks.capt");
    std::fs::copy(common::fixture("marks.capt"), &capt).unwrap();
    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "transcript".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let written = std::fs::read_to_string(dir.path().join("marks.txt")).unwrap();
    assert_eq!(common::normalize(&written), common::golden("marks.txt"));
}

#[test]
fn a_transcript_takes_labels_and_a_file_of_sounds_only() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("intro.capt");
    std::fs::write(
        &capt,
        "CAPT 1

00:00:00.000 --> 00:00:04.000 sound:laughter
",
    )
    .unwrap();
    let args = ["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "transcript".as_ref()];
    let out = sonisub(&[&args[..], &["--labels".as_ref(), "ru".as_ref()]].concat()).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let txt = std::fs::read_to_string(dir.path().join("intro.txt")).unwrap();
    assert_eq!(
        txt,
        "[00:00:00]
(смеётся)

"
    );
}
#[test]
fn render_writes_ttml() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("marks.capt");
    std::fs::copy(common::fixture("marks.capt"), &capt).unwrap();
    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "ttml".as_ref(), "-s".as_ref()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let written = std::fs::read_to_string(dir.path().join("marks.ttml")).unwrap();
    assert_eq!(common::normalize(&written), common::golden("marks.ttml"));
}
#[test]
fn render_writes_adr() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("marks.capt");
    std::fs::copy(common::fixture("marks.capt"), &capt).unwrap();
    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "adr".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let written = std::fs::read_to_string(dir.path().join("marks.adr.csv")).unwrap();
    assert_eq!(common::normalize(&written), common::golden("marks.adr.csv"));
}

#[test]
fn a_timeline_start_past_the_frame_rate_is_refused_only_for_adr() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("marks.capt");
    std::fs::copy(common::fixture("marks.capt"), &capt).unwrap();
    let args = ["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "adr".as_ref(), "--timeline-start".as_ref()];
    let out = sonisub(&[&args[..], &["01:00:00:25".as_ref()]].concat()).output().unwrap();
    assert!(!out.status.success());
    assert!(plain(&out).contains("--timeline-start"), "{}", plain(&out));
    let rate = ["01:00:00:29".as_ref(), "--fps".as_ref(), "29.97".as_ref(), "-f".as_ref()];
    let out = sonisub(&[&args[..], &rate[..]].concat()).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    // Drop-frame timecode is refused with what to do.
    let out = sonisub(&[&args[..], &["01:00:00;00".as_ref()]].concat()).output().unwrap();
    assert!(plain(&out).contains("non-drop frame"), "{}", plain(&out));
    // Other formats do not care about the timeline.
    let srt = ["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "srt".as_ref(), "--timeline-start".as_ref()];
    let out = sonisub(&[&srt[..], &["01:00:00:25".as_ref()]].concat()).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
}

#[test]
fn an_adr_list_with_no_rows_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("nospk.capt");
    std::fs::write(&capt, "CAPT 1\n\n00:00:00.000 --> 00:00:04.000 sound:phone\n").unwrap();
    let out = sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "adr".as_ref()]).output().unwrap();
    assert!(!out.status.success(), "{}", plain(&out));
    assert!(!dir.path().join("nospk.adr.csv").exists());
}

#[test]
fn an_adr_list_takes_labels() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("marks.capt");
    std::fs::copy(common::fixture("marks.capt"), &capt).unwrap();
    let args = ["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "adr".as_ref(), "--labels".as_ref(), "ru".as_ref()];
    let out = sonisub(&args).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let csv = std::fs::read_to_string(dir.path().join("marks.adr.csv")).unwrap();
    assert!(csv.contains("(смеётся)"), "{csv}");
}
#[test]
fn render_writes_ytt() {
    let dir = tempfile::tempdir().unwrap();
    let capt = dir.path().join("marks.capt");
    std::fs::copy(common::fixture("marks.capt"), &capt).unwrap();
    let out =
        sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "ytt".as_ref(), "-s".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let written = std::fs::read_to_string(dir.path().join("marks.ytt")).unwrap();
    assert_eq!(common::normalize(&written), common::golden("marks.ytt"));
}

#[test]
fn render_capt_in_the_library_writes_what_sonisub_render_writes() {
    use sonisub::job::{self, Format, Outputs};
    let dir = tempfile::tempdir().unwrap();
    let mut doc = sonisub::soniox::capt(&common::transcript());
    doc.name_speakers(&["Anna".into(), "Boris".into()], &Default::default());
    let text = format!("\u{feff}{}", doc.write());
    let capt = dir.path().join("dialog.capt");
    std::fs::write(&capt, &text).unwrap();

    let out =
        sonisub(&["render".as_ref(), capt.as_os_str(), "-t".as_ref(), "srt".as_ref(), "-s".as_ref()]).output().unwrap();
    assert!(out.status.success(), "{}", plain(&out));
    let by_cli = std::fs::read_to_string(dir.path().join("dialog.srt")).unwrap();
    assert!(by_cli.contains("Anna: Hi, today"), "{by_cli}");

    let lib = tempfile::tempdir().unwrap();
    let base = lib.path().join("dialog.srt");
    let layout = sonisub::srt::Layout { speaker_labels: true, by_speaker: true, ..Default::default() };
    let targets = [(Format::Srt, base.clone()), (Format::Premiere, Format::Premiere.path(&base))];
    let (files, cues) =
        job::render_capt(&text, "dialog.capt", &targets, &layout, &Outputs::default(), Some("en")).unwrap();
    assert_eq!((files.len(), cues), (2, 10));
    assert_eq!(std::fs::read_to_string(&base).unwrap(), by_cli, "the same subtitles as the command line");
    // The file has no language: the caller's is the Premiere default.
    let premiere = std::fs::read_to_string(Format::Premiere.path(&base)).unwrap();
    assert!(premiere.contains("\"en\""), "{premiere}");

    // A broken file is an error that names the file and the line.
    let err = job::render_capt(
        "CAPT 1\n\n00:00:01.000 --> 00:00:02.000\n{0}a{x}\n",
        "bad.capt",
        &targets,
        &layout,
        &Outputs::default(),
        None,
    )
    .unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("bad.capt is not a valid CAPT file") && err.contains("line 4"), "{err}");
}

#[test]
fn tracks_lists_the_audio_tracks_in_columns() {
    let run = |file: &str| sonisub(&["tracks".as_ref(), common::fixture(file).as_os_str()]).output().unwrap();
    let out = run("two-tracks.mp4");
    assert_eq!(plain(&out), "");
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "two-tracks.mp4");
    assert!(
        lines[1].starts_with("  1  aac  1 ch  eng  0:03  -") && lines[1].ends_with(" dB  Anna lav (default)"),
        "{text}"
    );
    assert!(lines[2].starts_with("  2  aac  1 ch  rus  0:02  -") && lines[2].ends_with(" dB  Bob lav"), "{text}");
    let silent = String::from_utf8(run("silent-default.mp4").stdout).unwrap();
    assert!(silent.contains("  1  aac  1 ch  -  0:03  silent  (default)"), "{silent}");
    assert_eq!(String::from_utf8(run("noaudio.mp4").stdout).unwrap(), "noaudio.mp4: no audio track\n");
    let missing = run("nope.mp4");
    assert_eq!(missing.status.code(), Some(1));
    assert!(plain(&missing).contains("cannot open"));
}

#[test]
fn several_tracks_show_their_cost_first_and_what_was_done_with_them() {
    let run = |fixture: &str, extra: &[&str]| {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("clip.mp4");
        std::fs::copy(common::fixture(fixture), &input).unwrap();
        let mock = MockSoniox::happy(common::transcript());
        let mut args: Vec<&std::ffi::OsStr> = vec![input.as_os_str()];
        let fixed = ["--api-key", "k", "--api-url", mock.url.as_str(), "--poll", "0.2"];
        args.extend(fixed.iter().chain(extra).map(std::ffi::OsStr::new));
        let out = sonisub(&args).output().unwrap();
        (out.status.success(), plain(&out))
    };
    let (ok, err) = run("two-tracks.mp4", &["--audio-track", "2,1"]);
    assert!(ok, "{err}");
    assert!(
        err.contains("1  to transcribe: up to 0:05 audio in 2 audio tracks (silent ones are not sent), ≈ $"),
        "{err}"
    );
    assert!(err.contains("; used Track 1 (Anna lav), Track 2 (Bob lav)"), "{err}");
    let (ok, err) = run("silent-default.mp4", &["--audio", "native"]);
    assert!(ok && err.contains("; Track 1 is silent, used Track 3"), "{err}");
    let (ok, err) = run("two-tracks.mp4", &["--audio-track", "3"]);
    assert!(!ok && err.contains("no audio track 3: the file has 2"), "{err}");
    let (_, err) = run("two-tracks.mp4", &["--audio-track", "all", "-n"]);
    assert!(err.contains("clip.mp4 (2 audio tracks)"), "{err}");
}

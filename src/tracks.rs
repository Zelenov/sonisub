//! The audio tracks of a file: which there are ([`list`]), how loud they are ([`measure`]) and which of
//! them are transcribed ([`Choice`]).
//!
//! Tracks are numbered from 1 in the order of the file, only audio counted: track N is ffmpeg's `0:a:N-1`.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use indicatif::ProgressBar;
use serde_json::{Value, json};

use crate::audio::{self, Backend, Level};
use crate::cancel::CancelToken;

/// An audio track, from the file's header.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Track {
    /// 1 is the first audio track.
    pub number: usize,
    /// `aac`, `pcm_s16le`...
    pub codec: String,
    pub channels: Option<usize>,
    /// The language tag as the file has it (`eng`).
    pub language: Option<String>,
    /// The name somebody gave the track (`Anna lav`).
    pub title: Option<String>,
    /// Length in seconds, when the header has it.
    pub duration_s: Option<f64>,
    /// How many seconds after the start of the file the track begins.
    pub start_s: f64,
    /// Transcribed when nothing else is asked for.
    pub default: bool,
    /// How loud it is; only [`measure`] fills it, and it stays `None` for a track that cannot be decoded.
    pub level: Option<Level>,
    /// The built-in decoder's id of the track; `None` when it cannot open the file.
    pub(crate) id: Option<u32>,
}

impl Track {
    pub(crate) fn new(number: usize, codec: String) -> Self {
        Self {
            number,
            codec,
            channels: None,
            language: None,
            title: None,
            duration_s: None,
            start_s: 0.0,
            default: false,
            level: None,
            id: None,
        }
    }

    /// "Track 2 (Anna lav)": the title, else the language, else only the number.
    pub fn name(&self) -> String {
        match self.title.as_ref().or(self.language.as_ref()) {
            Some(t) => format!("Track {} ({t})", self.number),
            None => format!("Track {}", self.number),
        }
    }
}

/// The audio tracks of `input`, from its header: nothing is decoded. Empty when the file has no audio track.
/// [`Backend::Auto`] asks ffmpeg's `ffprobe` about a file the built-in decoder cannot open.
pub fn list(input: &Path, backend: Backend) -> Result<Vec<Track>> {
    audio::list_tracks(input, backend)
}

/// [`list`], with [`Track::level`] of every track that can be decoded. Decodes the whole file.
pub fn measure(input: &Path, backend: Backend, pb: &ProgressBar, cancel: &CancelToken) -> Result<Vec<Track>> {
    let mut tracks = list(input, backend)?;
    let sources: Vec<Source> = tracks.iter().map(|t| Source { track: t.number, channel: None }).collect();
    let levels = audio::extract_sources(input, &tracks, &sources, None, backend, pb, cancel)?;
    for (t, l) in tracks.iter_mut().zip(levels) {
        t.level = match l {
            Ok(a) => Some(a.level),
            Err(e) if e.is::<audio::NoAudio>() => Some(Level::SILENT),
            Err(e) => {
                log::info!("{}: track {} cannot be decoded ({e:#})", input.display(), t.number);
                None
            }
        };
    }
    Ok(tracks)
}

/// Which audio tracks are transcribed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Choice {
    /// The file's default track; when that one is silent, the loudest of the others.
    #[default]
    Default,
    /// Every audio track.
    All,
    /// These tracks, numbered from 1.
    Numbers(Vec<usize>),
}

impl Choice {
    /// What `--audio-track` takes: a number from 1, or `all`.
    pub fn parse(s: &str) -> Result<Self, String> {
        if s.eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        match s.parse() {
            Ok(n) if n > 0 => Ok(Self::Numbers(vec![n])),
            _ => Err("a track number from 1, or all".into()),
        }
    }

    /// Several of [`Choice::parse`] as one: `all` wins, no value is the default.
    pub fn of(given: &[Self]) -> Self {
        let mut numbers = Vec::new();
        for c in given {
            match c {
                Self::All => return Self::All,
                Self::Numbers(n) => numbers.extend_from_slice(n),
                Self::Default => {}
            }
        }
        if numbers.is_empty() { Self::Default } else { Self::Numbers(numbers) }
    }
}

/// What one transcription is made from: a track, or one channel of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Source {
    /// The track, from 1.
    pub track: usize,
    /// The channel, from 1, when the channels are split; `None`: all of them mixed.
    pub channel: Option<usize>,
}

impl Source {
    /// "Track 1 left (Boom)": the track's name with the channel.
    pub(crate) fn name(self, tracks: &[Track]) -> String {
        let Some(t) = tracks.iter().find(|t| t.number == self.track) else { return format!("Track {}", self.track) };
        let name = t.name();
        let Some(c) = self.channel else { return name };
        let channel = match (c, t.channels) {
            (1, Some(2)) => "left".to_string(),
            (2, Some(2)) => "right".to_string(),
            _ => format!("channel {c}"),
        };
        let number = format!("Track {}", t.number);
        name.replacen(&number, &format!("{number} {channel}"), 1)
    }

    /// `2`, or `2.1` for a channel: for file names and keys.
    pub(crate) fn key(self) -> String {
        match self.channel {
            Some(c) => format!("{}.{c}", self.track),
            None => self.track.to_string(),
        }
    }

    pub(crate) fn json(self) -> Value {
        match self.channel {
            Some(c) => json!({"track": self.track, "channel": c}),
            None => json!({"track": self.track}),
        }
    }

    pub(crate) fn from_json(v: &Value) -> Option<Self> {
        let n = |v: &Value| v.as_u64().and_then(|n| usize::try_from(n).ok());
        Some(Self { track: n(&v["track"])?, channel: n(&v["channel"]) })
    }
}

/// What `choice` means for a file with these `tracks`, in the order of the file. With `split_channels` every
/// channel of a track with more than one is a source of its own. An error names a track the file does not have.
pub fn sources(tracks: &[Track], choice: &Choice, split_channels: bool) -> Result<Vec<Source>> {
    let numbers = match choice {
        Choice::All => tracks.iter().map(|t| t.number).collect(),
        Choice::Default => tracks.iter().filter(|t| t.default).take(1).map(|t| t.number).collect(),
        Choice::Numbers(wanted) => {
            if let Some(n) = wanted.iter().find(|n| !tracks.iter().any(|t| t.number == **n)) {
                match tracks.len() {
                    1 => bail!("no audio track {n}: the file has 1"),
                    have => bail!("no audio track {n}: the file has {have} (`sonisub tracks` lists them)"),
                }
            }
            let mut n = wanted.clone();
            n.sort_unstable();
            n.dedup();
            n
        }
    };
    let mut out = Vec::new();
    for t in numbers.iter().filter_map(|n| tracks.iter().find(|t| t.number == *n)) {
        match t.channels {
            Some(c) if split_channels && c > 1 => {
                out.extend((1..=c).map(|c| Source { track: t.number, channel: Some(c) }));
            }
            _ => out.push(Source { track: t.number, channel: None }),
        }
    }
    if out.is_empty() && !tracks.is_empty() {
        return Err(anyhow!("no audio track to transcribe"));
    }
    Ok(out)
}

/// What became of one [`Source`].
#[derive(Debug, Clone, PartialEq)]
pub struct Used {
    pub source: Source,
    /// "Track 2 (Anna lav)".
    pub name: String,
    pub state: State,
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum State {
    /// Sent to Soniox: seconds of audio.
    Sent(f64),
    /// Transcribed by an earlier run that failed on a later track; not sent again.
    Reused,
    /// Digital silence, not sent.
    Silent,
    /// No decoder for it (only with [`Choice::All`]; a track asked for by number is an error).
    Unreadable,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(number: usize, channels: usize, title: Option<&str>, language: Option<&str>) -> Track {
        Track {
            channels: Some(channels),
            title: title.map(Into::into),
            language: language.map(Into::into),
            default: number == 1,
            ..Track::new(number, "aac".into())
        }
    }

    #[test]
    fn a_choice_is_resolved_against_the_file() {
        let t = [track(1, 2, None, None), track(2, 1, Some("Anna lav"), Some("eng"))];
        let get = |c: Choice, split| {
            sources(&t, &c, split).map(|s| s.iter().map(|s| s.key()).collect::<Vec<_>>()).map_err(|e| e.to_string())
        };
        assert_eq!(get(Choice::Default, false).unwrap(), ["1"]);
        assert_eq!(get(Choice::All, false).unwrap(), ["1", "2"]);
        assert_eq!(get(Choice::Numbers(vec![2, 1, 2]), false).unwrap(), ["1", "2"]);
        assert_eq!(get(Choice::All, true).unwrap(), ["1.1", "1.2", "2"]);
        assert!(get(Choice::Numbers(vec![1, 3]), false).unwrap_err().starts_with("no audio track 3: the file has 2"));
    }

    #[test]
    fn sources_are_named_by_title_then_language() {
        let t = [track(1, 2, None, None), track(2, 2, Some("Anna lav"), Some("eng")), track(3, 4, None, Some("rus"))];
        let name = |track, channel| Source { track, channel }.name(&t);
        assert_eq!(name(1, None), "Track 1");
        assert_eq!(name(1, Some(2)), "Track 1 right");
        assert_eq!(name(2, None), "Track 2 (Anna lav)");
        assert_eq!(name(2, Some(1)), "Track 2 left (Anna lav)");
        assert_eq!(name(3, Some(1)), "Track 3 channel 1 (rus)");
    }

    #[test]
    fn the_command_line_values_become_one_choice() {
        let of = |v: &[&str]| Choice::of(&v.iter().map(|s| Choice::parse(s).unwrap()).collect::<Vec<_>>());
        assert_eq!(of(&[]), Choice::Default);
        assert_eq!(of(&["2", "1"]), Choice::Numbers(vec![2, 1]));
        assert_eq!(of(&["2", "ALL"]), Choice::All);
        for bad in ["0", "-1", "x", ""] {
            assert!(Choice::parse(bad).is_err(), "{bad:?}");
        }
    }
}

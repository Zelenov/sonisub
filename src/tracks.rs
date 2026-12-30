//! The audio tracks of a file: which there are ([`list`]), how loud they are ([`measure`]) and which of
//! them are transcribed ([`Choice`]).
//!
//! Tracks are numbered from 1 in the order of the file, only audio counted: track N is ffmpeg's `0:a:N-1`.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use indicatif::ProgressBar;
use serde_json::{Value, json};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::TrackType;

use crate::audio::{self, Backend, Level, command, ffprobe, open};
use crate::cancel::CancelToken;
use crate::mp4;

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
    /// How many seconds after the start of the file the track begins, as the header has it. A chosen track's
    /// words are moved by it; without a choice the times count from the start of the default track.
    pub start_s: f64,
    /// Transcribed when nothing else is asked for.
    pub default: bool,
    /// How loud it is; only [`measure`] fills it, and it stays `None` for a track that cannot be decoded.
    pub level: Option<Level>,
    /// The built-in decoder's id of the track; `None` when it cannot open the file.
    pub(crate) id: Option<u32>,
    /// The built-in decoder has a decoder for it.
    pub(crate) decodable: bool,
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
            decodable: false,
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
    let mp4 = mp4::audio_tracks(input).filter(|t| !t.is_empty());
    let probe = || {
        let exe = which::which("ffmpeg").map_err(|_| anyhow!("ffmpeg not found on PATH"))?;
        ffprobe_tracks(&exe, input)
    };
    match backend {
        Backend::Native => native_tracks(input, mp4.as_deref()),
        Backend::Ffmpeg => probe(),
        Backend::Auto => match native_tracks(input, mp4.as_deref()) {
            Ok(mut tracks) => {
                let had_default = tracks.iter().any(|t| t.default);
                // An MP4's header is read in full. What the built-in decoder does not tell about other files
                // (names, lengths, starts, tracks of an unknown codec) ffprobe does, if there is one.
                if mp4.is_some()
                    && tracks.iter().all(|t| t.channels.is_some() && t.duration_s.is_some())
                    && tracks.iter().any(|t| t.default && t.decodable)
                {
                    return Ok(tracks);
                }
                let Ok(more) = probe() else {
                    if let Some(t) = tracks.first_mut().filter(|_| !had_default) {
                        t.default = true;
                    }
                    return Ok(tracks);
                };
                if more.len() != tracks.len() {
                    // The numbers must be ffmpeg's, so ffmpeg reads the file.
                    return Ok(if mp4.is_some() { tracks } else { more });
                }
                // ffmpeg decodes the default track then, so it is the one ffmpeg takes.
                let theirs = !tracks.iter().any(|t| t.default && t.decodable);
                for (t, m) in tracks.iter_mut().zip(more) {
                    if theirs {
                        t.default = m.default;
                    }
                    t.channels = t.channels.or(m.channels);
                    t.duration_s = t.duration_s.or(m.duration_s);
                    if t.codec == "?" {
                        t.codec = m.codec;
                    }
                    if mp4.is_none() {
                        (t.title, t.start_s) = (m.title, m.start_s);
                        t.duration_s = m.duration_s.or(t.duration_s);
                    }
                }
                Ok(tracks)
            }
            Err(e) if !input.is_file() || which::which("ffmpeg").is_err() => Err(e),
            Err(_) => probe(),
        },
    }
}

fn native_tracks(input: &Path, mp4: Option<&[mp4::AudioTrack]>) -> Result<Vec<Track>> {
    let format = open(input)?;
    let default = format.default_track(TrackType::Audio).map(|t| t.id);
    let whole = format.media_info();
    let whole_s = whole.time_base.zip(whole.duration).and_then(|(b, d)| b.calc_duration(d)).map(|t| t.as_secs_f64());
    let known = |id: u32| {
        let t = format.tracks().iter().find(|t| t.id == id)?;
        Some((t, t.codec_params.as_ref().and_then(|p| p.audio())?))
    };
    let fill = |out: &mut Track, id: u32| {
        out.id = Some(id);
        out.default = default == Some(id);
        let Some((t, params)) = known(id) else { return };
        out.decodable =
            symphonia::default::get_codecs().make_audio_decoder(params, &AudioDecoderOptions::default()).is_ok();
        if let Some(d) = symphonia::default::get_codecs().get_audio_decoder(params.codec) {
            out.codec = d.codec.info.short_name.to_string();
        }
        out.channels = params.channels.as_ref().map(|c| c.count()).filter(|c| *c > 0);
        out.duration_s = t
            .num_frames
            .filter(|n| *n > 0)
            .zip(params.sample_rate)
            .map(|(n, r)| n as f64 / f64::from(r))
            .or(out.duration_s);
    };
    // An MP4's header lists every audio track, so the numbers are ffmpeg's also when one has a codec
    // the built-in decoder does not know.
    if let Some(found) = mp4 {
        return Ok(found
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, m)| {
                let mut t = Track::new(i + 1, m.codec);
                (t.language, t.title, t.duration_s, t.start_s) = (m.language, m.title, m.duration_s, m.start_s);
                fill(&mut t, m.id);
                t
            })
            .collect());
    }
    Ok(format
        .tracks()
        .iter()
        .filter(|t| t.codec_params.as_ref().is_some_and(|p| p.audio().is_some()))
        .enumerate()
        .map(|(i, t)| {
            let mut out = Track::new(i + 1, "?".into());
            out.language = t.language.clone().filter(|l| l != "und");
            out.duration_s = whole_s;
            fill(&mut out, t.id);
            out
        })
        .collect())
}

/// The tracks as `ffprobe`, next to `ffmpeg`, tells them.
fn ffprobe_tracks(ffmpeg: &Path, input: &Path) -> Result<Vec<Track>> {
    let out = command(&ffprobe(ffmpeg))
        .args(["-v", "error", "-select_streams", "a", "-of", "json", "-show_entries"])
        .arg(
            "stream=codec_name,codec_tag_string,channels,start_time,duration:stream_tags=language,title:\
             stream_disposition=default:format=start_time,duration",
        )
        .arg(input)
        .output()
        .context("cannot start ffprobe")?;
    if !out.status.success() {
        bail!("ffprobe: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: Value = serde_json::from_slice(&out.stdout).context("ffprobe's answer")?;
    let secs = |v: &Value| v.as_str().and_then(|s| s.parse::<f64>().ok()).filter(|s| s.is_finite());
    let text = |v: &Value| {
        // A line break in a name would break the lines of the subtitles.
        let s: String = v.as_str()?.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        Some(s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let file_start = secs(&v["format"]["start_time"]).unwrap_or(0.0);
    let mut tracks: Vec<Track> = Vec::new();
    // ffmpeg's own pick: a track marked default, then the most channels, then the first.
    let mut best: Option<(bool, usize)> = None;
    let mut default = 0;
    for (i, s) in v["streams"].as_array().into_iter().flatten().enumerate() {
        let codec = text(&s["codec_name"]).or_else(|| text(&s["codec_tag_string"])).unwrap_or_else(|| "?".into());
        let mut t = Track::new(i + 1, codec);
        t.channels = s["channels"].as_u64().and_then(|c| usize::try_from(c).ok()).filter(|c| *c > 0);
        t.language = text(&s["tags"]["language"]).filter(|l| l != "und");
        t.title = text(&s["tags"]["title"]);
        t.duration_s = secs(&s["duration"]).or_else(|| secs(&v["format"]["duration"]));
        t.start_s = secs(&s["start_time"]).map_or(0.0, |s| (s - file_start).max(0.0));
        let score = (s["disposition"]["default"].as_u64() == Some(1), t.channels.unwrap_or(0));
        if best.is_none_or(|b| score > b) {
            (best, default) = (Some(score), i);
        }
        tracks.push(t);
    }
    if let Some(t) = tracks.get_mut(default) {
        t.default = true;
    }
    // Older ffmpeg versions do not tell the name of an MP4's track.
    if let Some(names) = mp4::audio_tracks(input).filter(|n| n.len() == tracks.len()) {
        for (t, n) in tracks.iter_mut().zip(names) {
            t.title = t.title.take().or(n.title);
        }
    }
    Ok(tracks)
}

/// [`list`], with [`Track::level`] of every track that can be decoded. Decodes the whole file.
pub fn measure(input: &Path, backend: Backend, pb: &ProgressBar, cancel: &CancelToken) -> Result<Vec<Track>> {
    let mut tracks = list(input, backend)?;
    let sources: Vec<Source> = tracks.iter().map(|t| Source { track: t.number, channel: None }).collect();
    let levels = audio::extract_sources(input, &tracks, &sources, None, backend, pb, cancel)?;
    for (t, l) in tracks.iter_mut().zip(levels) {
        t.level = match l {
            Ok(a) => {
                t.duration_s = t.duration_s.or(Some(a.audio.duration_s));
                Some(a.level)
            }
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

/// What one transcription is made from: a track, or one channel of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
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
pub(crate) fn sources(tracks: &[Track], choice: &Choice, split_channels: bool) -> Result<Vec<Source>> {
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
        if split_channels && t.channels.is_none() && *choice != Choice::All {
            bail!("the channels of audio track {} cannot be split: their number is not known", t.number);
        }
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
#[non_exhaustive]
pub struct Used {
    /// The track or channel.
    pub source: Source,
    /// "Track 2 (Anna lav)".
    pub name: String,
    /// Whether it was sent.
    pub state: State,
}

/// Whether a [`Source`] was sent to Soniox, and if not, why.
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
}

//! Audio extraction: any supported container -> 16 kHz mono FLAC in a temp file.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Error, Result, anyhow, bail};
use flacenc::component::BitRepr;
use flacenc::error::Verify;
use indicatif::ProgressBar;
use serde_json::Value;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::cancel::{CancelToken, Cancelled};
use crate::mp4;
use crate::tracks::{Source, Track};

pub const RATE: u32 = 16_000;

/// How to extract audio.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    /// Built-in decoder, ffmpeg if it fails and is on PATH.
    #[default]
    Auto,
    /// Built-in decoder only.
    Native,
    /// ffmpeg only.
    Ffmpeg,
}

pub struct Extracted {
    pub path: PathBuf,
    pub duration_s: f64,
    /// Peak level 0..1, when known (built-in decoder only).
    pub peak: Option<f32>,
}

/// The input has nothing to transcribe: no audio track, or a track without samples.
/// Not a failure of the tool, so callers can tell it apart from real errors.
#[derive(Debug)]
pub struct NoAudio(pub String);

impl std::fmt::Display for NoAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoAudio {}

/// Peak below this (about -60 dBFS) is treated as digital silence.
pub const SILENCE_PEAK: f32 = 0.001;

/// How loud a track is, over its whole length.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Level {
    /// Highest sample, 0..1.
    pub peak: f32,
    /// Mean loudness (RMS), 0..1.
    pub rms: f32,
}

impl Level {
    /// No sound at all.
    pub const SILENT: Self = Self { peak: 0.0, rms: 0.0 };

    /// Digital silence: such a track is not sent to Soniox.
    pub fn is_silent(self) -> bool {
        self.peak < SILENCE_PEAK
    }

    /// The mean loudness in dBFS (0 is the loudest there is, speech is about -30 to -15).
    pub fn db(self) -> f32 {
        20.0 * self.rms.max(1e-6).log10()
    }
}

/// What a file's header says about its audio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Probe {
    NoAudio,
    /// Length in seconds, when the header has it.
    Audio(Option<f64>),
}

/// The container, its header read.
fn open(input: &Path) -> Result<Box<dyn FormatReader>> {
    let file = File::open(input).with_context(|| format!("cannot open {}", input.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = input.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .context("unsupported container")
}

/// Reads only the container header: is there an audio track, and how long is it. No decoding.
pub fn probe(input: &Path) -> Result<Probe> {
    let format = open(input)?;
    let Some(track) = format.default_track(TrackType::Audio) else { return Ok(Probe::NoAudio) };
    let rate = track.codec_params.as_ref().and_then(|p| p.audio()).and_then(|a| a.sample_rate);
    Ok(Probe::Audio(track.num_frames.zip(rate).map(|(n, r)| n as f64 / r as f64)))
}

/// Extracts the audio of `input` into `out`. Stops with [`Cancelled`] soon after `cancel` is set.
pub fn extract(
    input: &Path,
    out: &Path,
    backend: Backend,
    pb: &ProgressBar,
    cancel: &CancelToken,
) -> Result<Extracted> {
    let ffmpeg = || which::which("ffmpeg").ok();
    match backend {
        Backend::Native => native(input, out, pb, cancel),
        Backend::Ffmpeg => {
            let exe = ffmpeg().ok_or_else(|| anyhow!("ffmpeg not found on PATH"))?;
            with_ffmpeg(&exe, input, out, pb, cancel)
        }
        Backend::Auto => match native(input, out, pb, cancel) {
            Ok(x) => Ok(x),
            Err(e) if cancel.is_cancelled() || e.is::<NoAudio>() => Err(e),
            Err(e) => match ffmpeg() {
                Some(exe) => {
                    pb.println(format!("  built-in decoder failed ({e:#}), falling back to ffmpeg"));
                    log::info!("built-in decoder failed on {} ({e:#}), falling back to ffmpeg", input.display());
                    with_ffmpeg(&exe, input, out, pb, cancel)
                }
                None => Err(e.context("built-in decoder failed and ffmpeg is not on PATH")),
            },
        },
    }
}

fn native(input: &Path, out: &Path, pb: &ProgressBar, cancel: &CancelToken) -> Result<Extracted> {
    let format = open(input)?;
    let id = format.default_track(TrackType::Audio).ok_or_else(|| NoAudio("no audio track".into()))?.id;
    let sound = decode(format, &[(id, None)], true, pb, cancel)?.pop().expect("one target")?;
    pb.set_message("encoding FLAC");
    write_flac(&sound.samples, out)?;
    Ok(sound.extracted(out))
}

/// One decoded track or channel, 16 kHz mono.
#[derive(Default)]
struct Sound {
    /// Empty when only the level was wanted.
    samples: Vec<i16>,
    count: u64,
    peak: u16,
    squares: f64,
    /// Seconds from the first packet of the file to the first of this track.
    start_s: f64,
}

impl Sound {
    /// Counts the samples from `from` on into the level; without `keep` they are dropped then.
    fn measured(&mut self, from: usize, keep: bool) {
        for s in &self.samples[from..] {
            self.peak = self.peak.max(s.unsigned_abs());
            self.squares += f64::from(*s) * f64::from(*s);
        }
        self.count += (self.samples.len() - from) as u64;
        if !keep {
            self.samples.clear();
        }
    }

    fn level(&self) -> Level {
        let full = f64::from(i16::MAX);
        Level {
            peak: f32::from(self.peak) / i16::MAX as f32,
            rms: ((self.squares / self.count.max(1) as f64).sqrt() / full) as f32,
        }
    }

    fn extracted(&self, path: &Path) -> Extracted {
        Extracted {
            path: path.to_path_buf(),
            duration_s: self.count as f64 / f64::from(RATE),
            peak: Some(self.level().peak),
        }
    }
}

/// A track being decoded, and what is made from it: all channels mixed (`None`), or single ones (from 1).
struct Decoding {
    id: u32,
    decoder: Box<dyn AudioDecoder>,
    outs: Vec<Out>,
}

struct Out {
    /// Its place in the targets.
    target: usize,
    channel: Option<usize>,
    resampler: Option<Resampler>,
    sound: Sound,
}

/// Decodes the `targets` (a track's id and a channel, or `None` for all channels mixed) in one pass over the
/// file. Without `keep` only their levels are measured. A target that has no decoder or no samples is an error
/// of its own; the others go on.
fn decode(
    mut format: Box<dyn FormatReader>,
    targets: &[(u32, Option<usize>)],
    keep: bool,
    pb: &ProgressBar,
    cancel: &CancelToken,
) -> Result<Vec<Result<Sound>>> {
    let mut results: Vec<Option<Result<Sound>>> = targets.iter().map(|_| None).collect();
    let mut decoding: Vec<Decoding> = Vec::new();
    let mut total = None;
    for (target, (id, channel)) in targets.iter().enumerate() {
        let out = Out { target, channel: *channel, resampler: None, sound: Sound::default() };
        if let Some(d) = decoding.iter_mut().find(|d| d.id == *id) {
            d.outs.push(out);
            continue;
        }
        let params = format.tracks().iter().find(|t| t.id == *id).and_then(|t| {
            let params = t.codec_params.as_ref().and_then(|p| p.audio())?;
            // Track length in frames, for the progress bar (time base is 1/sample_rate for audio tracks).
            Some((params.clone(), t.num_frames.filter(|_| params.sample_rate.is_some())))
        });
        let Some((params, frames)) = params else {
            results[target] = Some(Err(anyhow!("audio track has no codec parameters")));
            continue;
        };
        match symphonia::default::get_codecs().make_audio_decoder(&params, &AudioDecoderOptions::default()) {
            Ok(decoder) => {
                if decoding.is_empty() {
                    total = frames;
                }
                decoding.push(Decoding { id: *id, decoder, outs: vec![out] });
            }
            Err(e) => results[target] = Some(Err(Error::new(e).context("unsupported audio codec"))),
        }
    }
    if let Some(n) = total {
        pb.set_length(n);
    }
    // The bar follows the first track: the others are as long, or the bar waits at its end.
    let first = decoding.first().map(|d| d.id);
    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut decoded_frames = 0u64;
    let bases: Vec<_> = format.tracks().iter().map(|t| (t.id, t.time_base)).collect();
    // When the file's first packet is, and which tracks have had theirs.
    let mut began: Option<f64> = None;
    let mut seen: Vec<u32> = Vec::new();

    while !decoding.is_empty() {
        if cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).context("reading media"),
        };
        let first_packet = !seen.contains(&packet.track_id);
        let mut start_s = 0.0;
        if first_packet {
            seen.push(packet.track_id);
            let base = bases.iter().find(|(id, _)| *id == packet.track_id).and_then(|(_, b)| *b);
            let at = base.and_then(|b| b.calc_time(packet.pts)).map_or(0.0, |t| t.as_secs_f64().max(0.0));
            start_s = (at - *began.get_or_insert(at)).max(0.0);
        }
        let Some(i) = decoding.iter().position(|d| d.id == packet.track_id) else { continue };
        let d = &mut decoding[i];
        if first_packet {
            d.outs.iter_mut().for_each(|o| o.sound.start_s = start_s);
        }
        let buf = match d.decoder.decode(&packet) {
            Ok(b) => b,
            Err(SymError::DecodeError(_)) | Err(SymError::IoError(_)) => continue,
            // One track that cannot go on does not stop the others.
            Err(e) => {
                let why = format!("{e}");
                for o in decoding.remove(i).outs {
                    results[o.target] = Some(Err(anyhow!("{why}").context("decoding audio")));
                }
                continue;
            }
        };
        let channels = buf.spec().channels().count().max(1);
        let rate = buf.spec().rate();
        let frames = buf.frames();
        interleaved.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut interleaved);

        for o in &mut d.outs {
            mono.clear();
            match o.channel {
                None => {
                    mono.extend(interleaved.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
                }
                Some(c) => {
                    mono.extend(interleaved.chunks_exact(channels).map(|f| f.get(c - 1).copied().unwrap_or(0.0)));
                }
            }
            let from = o.sound.samples.len();
            o.resampler.get_or_insert_with(|| Resampler::new(rate, RATE)).push(&mono, &mut o.sound.samples);
            o.sound.measured(from, keep);
        }
        if Some(packet.track_id) == first {
            decoded_frames += frames as u64;
            pb.set_position(decoded_frames);
        }
    }
    for o in decoding.into_iter().flat_map(|d| d.outs) {
        let Out { target, resampler, mut sound, .. } = o;
        if let Some(mut rs) = resampler {
            let from = sound.samples.len();
            rs.finish(&mut sound.samples);
            sound.measured(from, keep);
        }
        results[target] =
            Some(if sound.count == 0 { Err(NoAudio("audio track has no samples".into()).into()) } else { Ok(sound) });
    }
    Ok(results.into_iter().map(|r| r.expect("every target has a result")).collect())
}

/// The tracks of a file, for [`crate::tracks::list`].
pub(crate) fn list_tracks(input: &Path, backend: Backend) -> Result<Vec<Track>> {
    let probe = || {
        let exe = which::which("ffmpeg").map_err(|_| anyhow!("ffmpeg not found on PATH"))?;
        ffprobe_tracks(&exe, input)
    };
    match backend {
        Backend::Native => native_tracks(input),
        Backend::Ffmpeg => probe(),
        Backend::Auto => match native_tracks(input) {
            Ok(mut tracks) => {
                // An MP4's header is read in full. What the built-in decoder does not tell about other files
                // (names, lengths, starts, tracks of an unknown codec) ffprobe does, if there is one.
                let mp4 = mp4::audio_tracks(input).is_some();
                if mp4 && tracks.iter().all(|t| t.channels.is_some()) {
                    return Ok(tracks);
                }
                let Ok(more) = probe() else { return Ok(tracks) };
                if more.len() != tracks.len() {
                    // The numbers must be ffmpeg's, so ffmpeg reads the file.
                    return Ok(if mp4 { tracks } else { more });
                }
                for (t, m) in tracks.iter_mut().zip(more) {
                    t.channels = t.channels.or(m.channels);
                    if !mp4 {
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

fn native_tracks(input: &Path) -> Result<Vec<Track>> {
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
        if let Some(d) = symphonia::default::get_codecs().get_audio_decoder(params.codec) {
            out.codec = d.codec.info.short_name.to_string();
        }
        out.channels = params.channels.as_ref().map(|c| c.count()).filter(|c| *c > 0);
        out.duration_s = t.num_frames.zip(params.sample_rate).map(|(n, r)| n as f64 / f64::from(r)).or(out.duration_s);
    };
    // An MP4's header lists every audio track, so the numbers are ffmpeg's also when one has a codec
    // the built-in decoder does not know.
    if let Some(found) = mp4::audio_tracks(input).filter(|t| !t.is_empty()) {
        return Ok(found
            .into_iter()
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
    let text = |v: &Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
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

/// The audio of one [`Source`].
pub(crate) struct SourceAudio {
    /// `path` is empty when only the level was wanted.
    pub audio: Extracted,
    pub level: Level,
    /// Where the track begins by its first packet; an MP4's edit list ([`Track::start_s`]) is not in it.
    pub start_s: f64,
}

/// Extracts every one of `sources` into `dir` (`2.flac`), or only measures them without one. An error in the
/// list is of that source alone.
pub(crate) fn extract_sources(
    input: &Path,
    tracks: &[Track],
    sources: &[Source],
    dir: Option<&Path>,
    backend: Backend,
    pb: &ProgressBar,
    cancel: &CancelToken,
) -> Result<Vec<Result<SourceAudio>>> {
    let ffmpeg = which::which("ffmpeg").ok().filter(|_| backend != Backend::Native);
    let by_ffmpeg = |exe: &Path, s: Source| ffmpeg_source(exe, input, s, dir, pb, cancel);
    if backend == Backend::Ffmpeg {
        let exe = ffmpeg.ok_or_else(|| anyhow!("ffmpeg not found on PATH"))?;
        return each(sources, cancel, |s| by_ffmpeg(&exe, s));
    }
    // A file only ffprobe could open has no ids.
    let ids: Option<Vec<_>> =
        sources.iter().map(|s| Some((tracks.iter().find(|t| t.number == s.track)?.id?, s.channel))).collect();
    let native = match ids {
        Some(ids) => open(input).and_then(|f| decode(f, &ids, dir.is_some(), pb, cancel)),
        None => Err(anyhow!("the built-in decoder cannot open the file")),
    };
    let sounds = match (native, &ffmpeg) {
        (Ok(s), _) => s,
        (Err(e), Some(exe)) if !cancel.is_cancelled() => {
            log::info!("built-in decoder failed on {} ({e:#}), falling back to ffmpeg", input.display());
            return each(sources, cancel, |s| by_ffmpeg(exe, s));
        }
        (Err(e), _) => return Err(e),
    };
    if dir.is_some() {
        pb.set_message("encoding FLAC");
    }
    let mut out = Vec::new();
    for (sound, source) in sounds.into_iter().zip(sources) {
        out.push(match (sound, &ffmpeg) {
            (Ok(sound), _) => {
                let path = dir.map(|d| flac_path(d, *source)).unwrap_or_default();
                if dir.is_some() {
                    write_flac(&sound.samples, &path)?;
                }
                Ok(SourceAudio { audio: sound.extracted(&path), level: sound.level(), start_s: sound.start_s })
            }
            (Err(e), Some(exe)) if !e.is::<NoAudio>() => {
                log::info!("built-in decoder failed on track {} ({e:#}), falling back to ffmpeg", source.track);
                stop_only_when_cancelled(by_ffmpeg(exe, *source))?
            }
            (Err(e), _) => Err(e),
        });
    }
    Ok(out)
}

fn each<T>(sources: &[Source], cancel: &CancelToken, f: impl Fn(Source) -> Result<T>) -> Result<Vec<Result<T>>> {
    let mut out = Vec::new();
    for s in sources {
        if cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        out.push(stop_only_when_cancelled(f(*s))?);
    }
    Ok(out)
}

/// An error of one source stays with it; being cancelled ends everything.
fn stop_only_when_cancelled<T>(r: Result<T>) -> Result<Result<T>> {
    match r {
        Err(e) if e.is::<Cancelled>() => Err(e),
        r => Ok(r),
    }
}

fn flac_path(dir: &Path, source: Source) -> PathBuf {
    dir.join(format!("{}.flac", source.key()))
}

/// One source through ffmpeg; what it wrote is decoded once more for the level and the exact length.
fn ffmpeg_source(
    exe: &Path,
    input: &Path,
    source: Source,
    dir: Option<&Path>,
    pb: &ProgressBar,
    cancel: &CancelToken,
) -> Result<SourceAudio> {
    let scratch = tempfile::Builder::new().prefix("sonisub-").tempdir().context("cannot create temp dir")?;
    let path = flac_path(dir.unwrap_or(scratch.path()), source);
    run_ffmpeg(exe, input, &path, Some(source), pb, cancel)?;
    let format = open(&path)?;
    let id = format.default_track(TrackType::Audio).ok_or_else(|| NoAudio("audio track has no samples".into()))?.id;
    let sound = decode(format, &[(id, None)], false, &ProgressBar::hidden(), cancel)?.pop().expect("one target")?;
    Ok(SourceAudio { audio: sound.extracted(&path), level: sound.level(), start_s: 0.0 })
}

fn write_flac(samples: &[i16], out: &Path) -> Result<()> {
    let signal: Vec<i32> = samples.iter().map(|&s| s as i32).collect();
    let config = flacenc::config::Encoder::default().into_verified().map_err(|(_, e)| anyhow!("flac config: {e:?}"))?;
    let source = flacenc::source::MemSource::from_samples(&signal, 1, 16, RATE as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow!("flac encoding failed: {e:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).map_err(|e| anyhow!("flac encoding failed: {e:?}"))?;
    let mut bytes = sink.as_slice().to_vec();
    // flacenc counts the short last block in STREAMINFO's minimum block size; the spec excludes it,
    // and strict decoders (symphonia) then take the stream for variable-blocksize and fail.
    // Layout: "fLaC", 4-byte block header, min block size (u16 BE), max block size (u16 BE).
    if bytes.len() > 12 && &bytes[..4] == b"fLaC" {
        bytes.copy_within(10..12, 8);
    }
    std::fs::write(out, bytes).with_context(|| format!("cannot write {}", out.display()))
}

fn with_ffmpeg(exe: &Path, input: &Path, out: &Path, pb: &ProgressBar, cancel: &CancelToken) -> Result<Extracted> {
    run_ffmpeg(exe, input, out, None, pb, cancel)
}

/// `source`: this track or channel; `None` leaves the choice to ffmpeg.
fn run_ffmpeg(
    exe: &Path,
    input: &Path,
    out: &Path,
    source: Option<Source>,
    pb: &ProgressBar,
    cancel: &CancelToken,
) -> Result<Extracted> {
    let duration = probe_duration(exe, input);
    if let Some(d) = duration {
        pb.set_length((d * 1000.0) as u64);
    }
    pb.set_message("ffmpeg");
    let mut pick: Vec<String> = Vec::new();
    if let Some(s) = source {
        pick.extend(["-map".into(), format!("0:a:{}", s.track - 1)]);
        if let Some(c) = s.channel {
            pick.extend(["-af".into(), format!("pan=mono|c0=c{}", c - 1)]);
        }
    }
    let mut child = command(exe)
        .args(["-hide_banner", "-nostats", "-loglevel", "error", "-y", "-i"])
        .arg(input)
        .args(pick)
        .args(["-vn", "-ac", "1", "-ar", &RATE.to_string(), "-c:a", "flac", "-progress", "pipe:1"])
        .arg(out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot start ffmpeg")?;
    let stdout = child.stdout.take().expect("piped stdout");
    let mut last_ms = 0u64;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Cancelled.into());
        }
        if let Some(v) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<u64>().ok()) {
            last_ms = v / 1000;
            pb.set_position(last_ms);
        }
    }
    let output = child.wait_with_output().context("ffmpeg failed")?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        if err.contains("does not contain any stream") || err.contains("matches no streams") {
            return Err(NoAudio("no audio track".into()).into());
        }
        bail!("ffmpeg exited with {}: {}", output.status, err.trim());
    }
    Ok(Extracted { path: out.to_path_buf(), duration_s: duration.unwrap_or(last_ms as f64 / 1000.0), peak: None })
}

fn ffprobe(ffmpeg: &Path) -> PathBuf {
    ffmpeg.with_file_name(if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" })
}

fn probe_duration(ffmpeg: &Path, input: &Path) -> Option<f64> {
    let out = command(&ffprobe(ffmpeg))
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(input)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// A console program started without a console window of its own: a GUI app using this crate
/// would otherwise flash one per file on Windows.
fn command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Streaming windowed-sinc resampler (polyphase table, Blackman window).
struct Resampler {
    step: f64,
    half: usize,
    table: Vec<Vec<f32>>,
    buf: Vec<f32>,
    pos: f64,
}

const PHASES: usize = 256;

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        let ratio = from as f64 / to as f64;
        // Cutoff a bit below the output Nyquist, 16 zero crossings of the output-rate sinc per side.
        let cutoff = 0.5 * 0.92 / ratio.max(1.0);
        let half = (16.0 * ratio.max(1.0)).ceil() as usize;
        let table = (0..=PHASES)
            .map(|p| {
                let frac = p as f64 / PHASES as f64;
                let mut row: Vec<f64> = (0..2 * half)
                    .map(|j| {
                        let x = j as f64 - (half as f64 - 1.0) - frac;
                        let s = if x == 0.0 {
                            1.0
                        } else {
                            (std::f64::consts::PI * 2.0 * cutoff * x).sin() / (std::f64::consts::PI * 2.0 * cutoff * x)
                        };
                        let t = (x / half as f64).clamp(-1.0, 1.0);
                        let w = 0.42
                            + 0.5 * (std::f64::consts::PI * t).cos()
                            + 0.08 * (2.0 * std::f64::consts::PI * t).cos();
                        s * w
                    })
                    .collect();
                let sum: f64 = row.iter().sum();
                row.iter_mut().for_each(|v| *v /= sum);
                row.into_iter().map(|v| v as f32).collect()
            })
            .collect();
        // Leading zeros so that output sample 0 is centred on input sample 0.
        Self { step: ratio, half, table, buf: vec![0.0; half], pos: half as f64 }
    }

    fn push(&mut self, input: &[f32], out: &mut Vec<i16>) {
        self.buf.extend_from_slice(input);
        loop {
            let i0 = self.pos.floor() as usize;
            if i0 + self.half >= self.buf.len() {
                break;
            }
            let frac = self.pos - i0 as f64;
            let row = &self.table[(frac * PHASES as f64).round() as usize];
            let start = i0 + 1 - self.half;
            let acc: f32 = row.iter().zip(&self.buf[start..start + 2 * self.half]).map(|(a, b)| a * b).sum();
            out.push((acc.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
            self.pos += self.step;
        }
        let drop = (self.pos.floor() as usize).saturating_sub(self.half);
        if drop > 0 {
            self.buf.drain(..drop);
            self.pos -= drop as f64;
        }
    }

    fn finish(&mut self, out: &mut Vec<i16>) {
        let tail = vec![0.0; self.half + 1];
        self.push(&tail, out);
    }
}

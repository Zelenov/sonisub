//! Everything that happens to one input file: media -> audio -> Soniox -> .srt (and other formats), and cleanup.
//! Knows nothing about batches, log files or the command line.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use serde_json::{Value, json};

use crate::audio;
use crate::cancel::{CancelToken, Cancelled};
use crate::merge::{self, Part};
use crate::progress::{Callback, Estimate, Reporter, Stage};
use crate::soniox::{self, Client, RemoteGuard};
use crate::srt;
use crate::tracks::{self, Choice, Source, State, Used};
use captions::{ass, vtt};

/// What gets written for a file. New formats come in minor releases: a `match` needs a `_` arm.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    /// Subtitles: `clip.srt`.
    Srt,
    /// WebVTT subtitles, the same cues: `clip.vtt`.
    Vtt,
    /// ASS subtitles, the same cues, a style per speaker: `clip.ass`.
    Ass,
    /// Premiere Pro transcript (Text panel > Transcript > ... > Import Static Transcript): `clip.premiere.json`.
    Premiere,
    /// CAPT, the whole transcript as small text, every other format can be made from: `clip.capt`.
    Capt,
    /// YouTube's SBV, the same cues as SRT: `clip.sbv`.
    Sbv,
    /// Enhanced LRC, a time before every word, for karaoke and music apps: `clip.lrc`.
    Lrc,
    /// A plain text transcript, a paragraph per speaker turn, sounds and voices as labels: `clip.txt` (also
    /// `text`, `txt`).
    #[cfg_attr(feature = "cli", value(aliases = ["text", "txt"]))]
    Transcript,
    /// TTML / IMSC 1.1 Text: speakers, places, italic and languages: `clip.ttml`.
    Ttml,
    /// A DaVinci Resolve Fairlight ADR cue list: `clip.adr.csv`.
    Adr,
    /// YTT, YouTube's own timed text (srv3): a time for every word, places, italic: `clip.ytt`.
    Ytt,
}

impl Format {
    /// Subtitles and cue lists: a file of them with no cue is empty, not written.
    fn has_cues(self) -> bool {
        matches!(
            self,
            Format::Srt
                | Format::Vtt
                | Format::Ass
                | Format::Sbv
                | Format::Lrc
                | Format::Ttml
                | Format::Adr
                | Format::Ytt
        )
    }

    /// Where this format goes for the output base path (`clip.srt` -> `clip.premiere.json`).
    pub fn path(self, output: &Path) -> PathBuf {
        match self {
            Format::Srt => output.to_path_buf(),
            Format::Vtt => output.with_extension("vtt"),
            Format::Ass => output.with_extension("ass"),
            Format::Premiere => output.with_extension("premiere.json"),
            Format::Capt => output.with_extension("capt"),
            Format::Sbv => output.with_extension("sbv"),
            Format::Lrc => output.with_extension("lrc"),
            Format::Transcript => output.with_extension("txt"),
            Format::Ttml => output.with_extension("ttml"),
            Format::Adr => output.with_extension("adr.csv"),
            Format::Ytt => output.with_extension("ytt"),
        }
    }
}

/// How the formats are written, beyond the cue layout.
#[derive(Debug, Clone, Default)]
pub struct Outputs {
    /// Speaker names and word highlight for [`Format::Ass`].
    pub ass: ass::Options,
    /// Frame rate, timeline start and cue limits for [`Format::Adr`].
    pub adr: captions::adr::Options,
    /// The language of the sound and voice labels of the transcript and the ADR list (`en`, `ru`);
    /// `None`: Russian for a Russian transcript, else English.
    pub labels: Option<String>,
}

/// What to do with a file.
#[derive(Debug, Clone)]
pub struct Options {
    /// Soniox async model.
    pub model: String,
    /// Language hints ("ru", "en", ...).
    pub languages: Vec<String>,
    pub strict_languages: bool,
    /// Names and terms that help recognition.
    pub context: Option<String>,
    /// Speaker diarization; also makes a speaker change start a new cue.
    pub diarization: bool,
    pub audio: audio::Backend,
    /// Which audio tracks are transcribed. Each is sent (and paid for) on its own; with several, the speakers
    /// are named by track.
    pub audio_tracks: Choice,
    /// Every channel of a chosen track with more than one is transcribed on its own, like a track: for a
    /// stereo track whose channels are two microphones.
    pub split_channels: bool,
    /// With several tracks: keep both copies of speech two of them heard, instead of the surer one.
    pub keep_duplicates: bool,
    /// Where the temporary audio goes (default: system temp).
    pub temp_dir: Option<PathBuf>,
    /// Keep the temporary audio instead of deleting it.
    pub keep_audio: bool,
    /// Save the raw transcript as `<output>.soniox.json` (an empty one is always saved, as a marker).
    pub keep_json: bool,
    /// What to write; files that already exist are left alone unless `force`.
    pub formats: Vec<Format>,
    /// Overwrite existing outputs and ignore a saved `.soniox.json` (transcribe again).
    pub force: bool,
    pub layout: srt::Layout,
    /// How the formats are written beyond the layout.
    pub outputs: Outputs,
    /// Interval between transcription status checks.
    pub poll: Duration,
    /// Printed before progress lines, e.g. "[2/5]".
    pub prefix: String,
    /// Sent to Soniox as `client_reference_id`, to find this run's cost in the usage logs.
    pub reference: String,
    /// Draw stage bars here, under a batch's overall bar; they are cleared when the file is done.
    pub progress: Option<MultiProgress>,
    /// Called with where the job is: extract, upload, transcribe (estimated), download, write.
    /// See [`crate::progress`]; it runs on the job's threads. `None` reports nothing.
    pub on_progress: Option<Callback>,
    /// Stops this job's extraction and polling; give the [`Client`] the same token
    /// ([`Client::with_cancel`]) to stop its uploads and retries too. The process-wide
    /// [`crate::cancel::interrupt`] stops every job.
    pub cancel: CancelToken,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            model: "stt-async-v3".into(),
            languages: vec!["en".into(), "ru".into()],
            strict_languages: false,
            context: None,
            diarization: true,
            audio: audio::Backend::Auto,
            audio_tracks: Choice::Default,
            split_channels: false,
            keep_duplicates: false,
            temp_dir: None,
            keep_audio: false,
            keep_json: true,
            formats: vec![Format::Srt],
            force: false,
            layout: srt::Layout::default(),
            outputs: Outputs::default(),
            poll: Duration::from_secs(3),
            prefix: String::new(),
            reference: "sonisub".into(),
            progress: None,
            on_progress: None,
            cancel: CancelToken::new(),
        }
    }
}

#[derive(Debug)]
pub enum Outcome {
    /// Outputs written (`files`; `cues` counts subtitles, 0 with only a Premiere transcript). `cached`: the transcript came
    /// from an existing `.soniox.json`, no API call. `uploaded_s`: seconds of audio sent to Soniox (what is paid for),
    /// of all tracks together. `tracks`: what became of each audio track or channel, when it is not simply the
    /// file's default track that was sent.
    Written {
        files: Vec<PathBuf>,
        cues: usize,
        json: Option<PathBuf>,
        cached: bool,
        uploaded_s: Option<f64>,
        tracks: Vec<Used>,
    },
    /// Every output already exists and `force` is off.
    Skipped { files: Vec<PathBuf> },
    /// Nothing to transcribe: no audio track, or a track without samples.
    NoAudio { reason: String },
    /// Audio is there but has no words: digital silence (detected locally, `uploaded_s` is `None`),
    /// or Soniox found nothing. No .srt is written; an empty transcript is kept as `marker` so later
    /// runs (and plans) know the file is checked and nothing is paid for twice.
    /// `tracks` as in `Written`.
    NoSpeech { marker: Option<PathBuf>, cached: bool, uploaded_s: Option<f64>, tracks: Vec<Used> },
}

impl Outcome {
    /// Seconds of audio this call sent to Soniox.
    pub fn uploaded_s(&self) -> Option<f64> {
        match self {
            Outcome::Written { uploaded_s, .. } | Outcome::NoSpeech { uploaded_s, .. } => *uploaded_s,
            _ => None,
        }
    }

    /// How many transcriptions this call paid for: one per audio track sent.
    pub fn uploads(&self) -> usize {
        match self {
            Outcome::Written { uploaded_s: Some(_), tracks, .. }
            | Outcome::NoSpeech { uploaded_s: Some(_), tracks, .. } => {
                tracks.iter().filter(|t| matches!(t.state, State::Sent(_))).count().max(1)
            }
            _ => 0,
        }
    }
}

/// Where the transcript for `output` is kept: `clip.srt` -> `clip.soniox.json`.
pub fn transcript_path(output: &Path) -> PathBuf {
    output.with_extension("soniox.json")
}

/// Where the finished tracks of a job that failed on a later one wait for the next run:
/// `clip.soniox.partial.json`.
fn partial_path(output: &Path) -> PathBuf {
    output.with_extension("soniox.partial.json")
}

enum Origin {
    /// Fresh from Soniox, with the seconds of audio sent.
    Api(Value, Option<f64>, Vec<Used>),
    /// Saved earlier next to the output.
    Cache(Value, PathBuf),
    /// The input itself is a transcript.
    Input(Value),
}

/// Outputs of `formats` for the base path `output` that still have to be written (all of them with `force`).
pub fn missing_outputs(output: &Path, formats: &[Format], force: bool) -> Vec<(Format, PathBuf)> {
    formats.iter().map(|f| (*f, f.path(output))).filter(|(_, p)| force || !p.exists()).collect()
}

/// Makes subtitles for `input` and writes them to `output` (the .srt path; other formats go next to it,
/// see [`Format::path`]). Outputs that already exist are kept unless `force`.
///
/// `input` is a media file, or a `.json` Soniox transcript (then no API call is made and `client` may be `None`).
/// A `.soniox.json` already lying next to `output` is used instead of calling the API, unless `force`.
/// Temp audio and everything created on Soniox are removed before returning, on success and on error.
pub fn process(input: &Path, output: &Path, opts: &Options, client: Option<&Client>) -> Result<Outcome> {
    let meta = std::fs::metadata(input).map_err(|_| anyhow!("file not found: {}", input.display()))?;
    if !meta.is_file() {
        bail!("not a file: {}", input.display());
    }
    if meta.len() == 0 {
        bail!("empty file: {}", input.display());
    }
    let targets = missing_outputs(output, &opts.formats, opts.force);
    if targets.is_empty() {
        check_existing_tracks(input, output, opts)?;
        return Ok(Outcome::Skipped { files: opts.formats.iter().map(|f| f.path(output)).collect() });
    }

    let rep = Reporter::new(opts.on_progress.clone());
    let cache = transcript_path(output);
    let partial = partial_path(output);
    let source = if is_transcript(input) {
        Origin::Input(read_transcript(input)?)
    } else if cache.is_file() && !opts.force {
        let saved = read_transcript(&cache).context("use --force to transcribe again")?;
        check_saved_tracks(input, &saved, opts).with_context(|| format!("{}", cache.display()))?;
        Origin::Cache(saved, cache.clone())
    } else {
        // What the file has is said before a missing key is.
        let sources = match wanted(input, opts) {
            Ok(s) => s,
            Err(e) => return Ok(Outcome::NoAudio { reason: e.downcast::<audio::NoAudio>()?.0 }),
        };
        let client = client.ok_or_else(soniox::missing_key)?;
        match transcribe_with(input, opts, client, &rep, sources, Some(partial.as_path())) {
            Ok(Transcribed { transcript: Some(t), sent_s, tracks }) => Origin::Api(t, sent_s, tracks),
            Ok(Transcribed { transcript: None, tracks, .. }) => {
                // Digital silence: nothing was sent; the marker still tells later runs (and plans) it's checked.
                let mut marker = json!({"text": "", "tokens": [], "sonisub": "digital silence, not sent to Soniox"});
                merge::record(&mut marker, &tracks);
                std::fs::write(&cache, serde_json::to_string_pretty(&marker)?)
                    .with_context(|| format!("cannot write {}", cache.display()))?;
                rep.mark(Stage::Writing, 1.0);
                return Ok(Outcome::NoSpeech { marker: Some(cache), cached: false, uploaded_s: None, tracks });
            }
            // Anything but "no audio track" is a real error.
            Err(e) => return Ok(Outcome::NoAudio { reason: e.downcast::<audio::NoAudio>()?.0 }),
        }
    };

    let (mut transcript, json, cached, uploaded_s, tracks) = match source {
        Origin::Input(t) => (t, None, false, None, Vec::new()),
        Origin::Cache(t, path) => (t, Some(path), true, None, Vec::new()),
        Origin::Api(t, secs, tracks) => {
            // An empty transcript is always kept: it is the "already checked, no speech" marker.
            let keep = opts.keep_json || !srt::has_speech(&t);
            if keep {
                std::fs::write(&cache, serde_json::to_string_pretty(&t)?)
                    .with_context(|| format!("cannot write {}", cache.display()))?;
            }
            drop_partial(&partial, &tracks);
            (t, keep.then_some(cache), false, secs, tracks)
        }
    };

    if !srt::has_speech(&transcript) {
        rep.mark(Stage::Writing, 1.0);
        return Ok(Outcome::NoSpeech { marker: json, cached, uploaded_s, tracks });
    }
    rep.mark(Stage::Writing, 0.0);
    if opts.keep_duplicates {
        merge::keep_duplicates(&mut transcript);
    }
    // Tracks are speakers whether or not Soniox told voices apart.
    let by_track = merge::has_several(&transcript);
    let mut layout = srt::Layout { by_speaker: opts.diarization || by_track, ..opts.layout.clone() };
    let mut outputs = opts.outputs.clone();
    let hint = opts.languages.first().map(String::as_str);
    let seed = transcript["id"].as_str().unwrap_or_default();
    // Every output is a pass over the CAPT document, written or not, so `-t srt` and
    // `-t srt,capt` (or `render clip.capt`) give the same subtitles.
    let mut doc = soniox::capt(&transcript);
    if !is_transcript(input) {
        doc.media = input.file_name().map(|n| n.to_string_lossy().into_owned());
    }
    if by_track {
        merge::name_tracks(&mut doc, &transcript, &layout.speaker_names);
        name_speakers(&mut doc, &srt::Layout::default(), &opts.outputs.ass);
        layout.speaker_names = speaker_names(&doc);
        outputs.ass.names = names_by_id(&doc);
    } else {
        merge::name_tracks(&mut doc, &transcript, &[]);
        name_speakers(&mut doc, &layout, &opts.outputs.ass);
    }
    let words = soniox::words(&transcript);
    let (files, cues) = write_outputs(&targets, &doc.to_words(), &words, &doc, &layout, &outputs, hint, seed)?;
    rep.mark(Stage::Writing, 1.0);
    Ok(Outcome::Written { files, cues, json, cached, uploaded_s, tracks })
}

/// The tracks `opts` asks for in `input`, read from its header. `None`: the default track, and nothing has to
/// be read. Fails with [`audio::NoAudio`] when there is no audio track.
pub(crate) fn wanted(input: &Path, opts: &Options) -> Result<Option<Wanted>> {
    if opts.audio_tracks == Choice::Default && !opts.split_channels {
        return Ok(None);
    }
    let tracks = tracks::list(input, opts.audio)?;
    if tracks.is_empty() {
        return Err(audio::NoAudio("no audio track".into()).into());
    }
    let sources = tracks::sources(&tracks, &opts.audio_tracks, opts.split_channels)?;
    Ok(Some(Wanted { tracks, sources }))
}

/// Audio tracks chosen, see [`wanted`].
pub(crate) struct Wanted {
    pub tracks: Vec<tracks::Track>,
    pub sources: Vec<Source>,
}

impl Wanted {
    /// The file's only track, whole: the same as not choosing one.
    fn is_all_there_is(&self) -> bool {
        self.tracks.len() == 1 && self.sources.iter().all(|s| s.channel.is_none())
    }

    /// Seconds of audio of all sources together, when the header has them all.
    pub fn audio_s(&self) -> Option<f64> {
        self.sources.iter().map(|s| self.tracks.iter().find(|t| t.number == s.track)?.duration_s).sum()
    }
}

/// The most that will be sent: [`wanted`], or a track with more channels to split if the default one may turn out
/// silent, without what an earlier run of the same job has already paid for.
pub(crate) fn still_to_pay(input: &Path, output: &Path, opts: &Options) -> Result<Option<Wanted>> {
    let Some(mut w) = wanted(input, opts)? else { return Ok(None) };
    if opts.audio_tracks == Choice::Default {
        for t in &w.tracks {
            let instead = tracks::sources(&w.tracks, &Choice::Numbers(vec![t.number]), opts.split_channels);
            w.sources = instead.ok().filter(|s| s.len() > w.sources.len()).unwrap_or(w.sources);
        }
    }
    let path = partial_path(output);
    let done = Partial::read(Some(&path), input, opts);
    w.sources.retain(|s| done.get(*s).is_none());
    Ok(Some(w))
}

/// An error when tracks were asked for and the `saved` transcript is of other ones: using it would give the
/// wrong speech, and transcribing again costs money nobody agreed to. Without a choice any saved one is right.
pub(crate) fn check_saved_tracks(input: &Path, saved: &Value, opts: &Options) -> Result<()> {
    let Some(w) = wanted(input, opts)? else { return Ok(()) };
    let default = || tracks::sources(&w.tracks, &Choice::Default, false).unwrap_or_default();
    let made_from = merge::made_from(saved).unwrap_or_else(default);
    if made_from == w.sources {
        return Ok(());
    }
    // Without a track asked for, another one is right too (the default was silent), split as asked.
    if opts.audio_tracks == Choice::Default {
        let numbers = Choice::Numbers(made_from.iter().map(|s| s.track).collect());
        if tracks::sources(&w.tracks, &numbers, opts.split_channels).is_ok_and(|s| s == made_from) {
            return Ok(());
        }
    }
    let list = made_from.iter().map(|s| s.key()).collect::<Vec<_>>().join(", ");
    bail!("the saved transcript is of audio track {list}, not of what was asked for; --force transcribes again")
}

/// [`check_saved_tracks`] for outputs that all exist: they are not "done" when they are of another track. Outputs
/// without a saved transcript do not say what they are of.
pub(crate) fn check_existing_tracks(input: &Path, output: &Path, opts: &Options) -> Result<()> {
    let cache = transcript_path(output);
    if opts.audio_tracks == Choice::Default || is_transcript(input) || !cache.is_file() {
        return Ok(());
    }
    check_saved_tracks(input, &read_transcript(&cache)?, opts).with_context(|| format!("{}", cache.display()))
}

fn names_by_id(doc: &captions::capt::Doc) -> std::collections::BTreeMap<String, String> {
    doc.speakers.iter().filter_map(|s| Some((s.id.clone(), s.name.clone()?))).collect()
}

/// A CAPT file's names of numbered speakers in order (`speaker:2 name:Anna` is the second), as
/// [`srt::Layout::speaker_names`] takes them. A speaker with another id is named by
/// [`ass::Options::names`] only.
pub fn speaker_names(doc: &captions::capt::Doc) -> Vec<String> {
    doc.speaker_names()
}

/// The names the user gave (`--speaker-names`, ASS names) into a CAPT file's header.
pub fn name_speakers(doc: &mut captions::capt::Doc, layout: &srt::Layout, ass: &ass::Options) {
    doc.name_speakers(&layout.speaker_names, &ass.names);
}

/// Writes every format of `targets`: subtitles from `cue_words`, the Premiere transcript from
/// `words`, CAPT from `doc` (the same speech with every piece of a word). A transcript from
/// Soniox passes `doc.to_words()` and Soniox's words (confidence to the third decimal), saved words
/// pass themselves twice. The files written and the number of cues of the first subtitles written
/// (0 with only a Premiere transcript, CAPT or a text transcript). `default_language` and `seed` are
/// for [`Format::Premiere`] ([`captions::premiere::build`]), which needs `words`.
#[allow(clippy::too_many_arguments)]
pub fn write_outputs(
    targets: &[(Format, PathBuf)],
    cue_words: &[captions::Word],
    words: &[captions::Word],
    doc: &captions::capt::Doc,
    layout: &srt::Layout,
    outputs: &Outputs,
    default_language: Option<&str>,
    seed: &str,
) -> Result<(Vec<PathBuf>, usize)> {
    if words.is_empty() && targets.iter().any(|(f, _)| *f == Format::Premiere) {
        bail!("no words for a Premiere transcript");
    }
    let mut cues = 0;
    let mut files = Vec::new();
    // Everything is made before anything is written, so a format with nothing to show leaves no
    // files behind.
    let mut made = Vec::new();
    let labels = outputs.labels.clone().unwrap_or_else(|| captions::labels::for_language(doc.lang.as_deref()).into());
    for (format, path) in targets {
        let (text, n) = match format {
            Format::Srt => captions::srt::build(cue_words, layout),
            Format::Vtt => vtt::build(cue_words, layout),
            Format::Ass => ass::build(cue_words, layout, &outputs.ass),
            Format::Sbv => captions::sbv::build(cue_words, layout),
            Format::Lrc => captions::lrc::build(cue_words, layout),
            Format::Transcript => (captions::transcript::build(doc, layout, &labels), 0),
            Format::Ttml => captions::ttml::build(doc, layout),
            Format::Adr => captions::adr::build(doc, layout, &outputs.adr, &labels).map_err(|e| anyhow!(e))?,
            Format::Ytt => captions::ytt::build(cue_words, layout),
            Format::Premiere => {
                let t = captions::premiere::build(words, layout, default_language, seed)
                    .ok_or_else(|| anyhow!("no words to write"))?;
                (serde_json::to_string_pretty(&t)?, 0)
            }
            Format::Capt => (doc.write(), 0),
        };
        if n == 0 && format.has_cues() {
            let why = if *format == Format::Adr {
                "no speech and no sound of a speaker for an ADR cue list"
            } else {
                "no words"
            };
            bail!("nothing to write in {}: {why}", path.display());
        }
        if cues == 0 {
            cues = n;
        }
        made.push((path, text));
    }
    for (path, text) in made {
        std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))?;
        files.push(path.clone());
    }
    Ok((files, cues))
}

/// The formats of `targets` made from the text of a CAPT file, no Soniox: what `sonisub render clip.capt`
/// does. `name` is what the file is called in messages and, without an id in the file, the seed of the
/// Premiere ids. A broken file is an error that lists its lines; a file without words is one too, unless
/// a text transcript is wanted and the file has sounds.
///
/// Speaker names in `layout.speaker_names` or `outputs.ass.names` win over the file's and go into a CAPT
/// written; without them the file's own are used. The language is the file's, else `fallback_language`
/// (for the Premiere transcript). Returns what [`write_outputs`] does.
pub fn render_capt(
    text: &str,
    name: &str,
    targets: &[(Format, PathBuf)],
    layout: &srt::Layout,
    outputs: &Outputs,
    fallback_language: Option<&str>,
) -> Result<(Vec<PathBuf>, usize)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut doc = captions::capt::Doc::parse(text).map_err(|errors| {
        let list: Vec<String> = errors.0.iter().map(|e| format!("  {e}")).collect();
        anyhow!("{name} is not a valid CAPT file:\n{}", list.join("\n"))
    })?;
    let words = doc.to_words();
    // A file of sounds only still has a transcript.
    let sounds = doc.sounds().next().is_some();
    if words.is_empty() && !(targets.iter().any(|(f, _)| *f == Format::Transcript) && sounds) {
        bail!("{name} has no words");
    }
    let mut layout = layout.clone();
    let mut outputs = outputs.clone();
    if layout.speaker_names.is_empty() {
        layout.speaker_names = speaker_names(&doc);
    } else {
        name_speakers(&mut doc, &layout, &outputs.ass);
    }
    outputs.ass.names = names_by_id(&doc);
    let seed = doc.id.clone().unwrap_or_else(|| name.to_string());
    let language = doc.lang.clone().or_else(|| fallback_language.map(str::to_string));
    write_outputs(targets, &words, &words, &doc, &layout, &outputs, language.as_deref(), &seed)
}

fn read_transcript(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    if text.trim().is_empty() {
        bail!("empty transcript file: {}", path.display());
    }
    let v: Value = serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))?;
    if !v["tokens"].is_array() {
        bail!("{} is not a Soniox transcript (no \"tokens\")", path.display());
    }
    Ok(v)
}

/// Media file -> Soniox transcript JSON and the seconds of audio sent; `None` if the audio is digital
/// silence (nothing is uploaded then). Fails with [`audio::NoAudio`] when there is no audio at all.
/// Several tracks ([`Options::audio_tracks`]) give one transcript, their speakers numbered through.
///
/// With `on_progress` set it reports `Extracting` through `Downloading`; `overall` stops at 0.95 because
/// `Writing` belongs to [`process`].
pub fn transcribe(input: &Path, opts: &Options, client: &Client) -> Result<Option<(Value, f64)>> {
    let rep = Reporter::new(opts.on_progress.clone());
    let heard = transcribe_with(input, opts, client, &rep, wanted(input, opts)?, None)?;
    Ok(heard.transcript.map(|t| (t, heard.sent_s.unwrap_or(0.0))))
}

/// What transcribing a file gave.
struct Transcribed {
    /// `None`: digital silence, nothing was sent.
    transcript: Option<Value>,
    /// Seconds of audio sent.
    sent_s: Option<f64>,
    tracks: Vec<Used>,
}

fn transcribe_with(
    input: &Path,
    opts: &Options,
    client: &Client,
    rep: &Reporter,
    wanted: Option<Wanted>,
    partial: Option<&Path>,
) -> Result<Transcribed> {
    // The temp dir (and the audio inside) is removed when it goes out of scope, whatever happens.
    let mut tmp = match &opts.temp_dir {
        Some(d) => tempfile::Builder::new().prefix("sonisub-").tempdir_in(d),
        None => tempfile::Builder::new().prefix("sonisub-").tempdir(),
    }
    .context("cannot create temp dir")?;
    if opts.keep_audio {
        tmp.disable_cleanup(true);
    }
    if let Some(w) = wanted.filter(|w| !w.is_all_there_is()) {
        return transcribe_tracks(input, opts, client, rep, &w, tmp.path(), partial);
    }

    let stem = input.file_stem().map_or("audio".into(), |s| s.to_string_lossy().into_owned());
    let audio_path = tmp.path().join(format!("{stem}.flac"));
    let pb = extract_bar(opts);
    let audio = rep
        .watch(Stage::Extracting, &pb, || audio::extract(input, &audio_path, opts.audio, &pb, &opts.cancel))
        .inspect_err(|_| pb.finish_and_clear())?;
    finish(opts, &pb, format!("extracted {} ({})", fmt_dur(audio.duration_s), fmt_size(&audio.path)));
    say_kept(opts, &audio.path);
    if audio.is_silent() {
        return match loudest_other(input, opts, rep, tmp.path())? {
            Some(other) => other.send(input, opts, client, rep, partial),
            None => Ok(Transcribed { transcript: None, sent_s: None, tracks: Vec::new() }),
        };
    }
    let transcript = send(&audio, opts, client, rep)?;
    Ok(Transcribed { transcript: Some(transcript), sent_s: Some(audio.duration_s), tracks: Vec::new() })
}

/// What is transcribed instead of a silent default track.
struct Fallback {
    wanted: Wanted,
    audio: Vec<Result<audio::SourceAudio>>,
    /// The default track, to say that it is silent.
    silent: Used,
}

impl Fallback {
    fn send(
        self,
        input: &Path,
        opts: &Options,
        client: &Client,
        rep: &Reporter,
        partial: Option<&Path>,
    ) -> Result<Transcribed> {
        let mut done = send_tracks(input, opts, client, rep, &self.wanted, self.audio, partial)?;
        done.tracks.insert(0, self.silent);
        Ok(done)
    }
}

/// The default track of `input` is silent: the loudest of the others (its channels, when they are split).
/// `None` when there is no other or they are silent too.
fn loudest_other(input: &Path, opts: &Options, rep: &Reporter, tmp: &Path) -> Result<Option<Fallback>> {
    let tracks = tracks::list(input, opts.audio)?;
    let Some(default) = tracks::sources(&tracks, &Choice::Default, false)?.first().copied() else { return Ok(None) };
    let mut others = tracks::sources(&tracks, &Choice::All, opts.split_channels)?;
    others.retain(|s| s.track != default.track);
    if others.is_empty() {
        return Ok(None);
    }
    let pb = extract_bar(opts);
    let _clear = ClearOnDrop(&pb);
    let audio = rep.watch(Stage::Extracting, &pb, || {
        audio::extract_sources(input, &tracks, &others, Some(tmp), opts.audio, &pb, &opts.cancel)
    })?;
    let loudest = others
        .iter()
        .zip(&audio)
        .filter_map(|(s, a)| Some((s.track, a.as_ref().ok().filter(|a| !a.level.is_silent())?.level.rms)))
        // The first of equally loud ones.
        .reduce(|a, b| if b.1 > a.1 { b } else { a });
    let Some((track, _)) = loudest else { return Ok(None) };
    let (sources, audio) = others.into_iter().zip(audio).filter(|(s, _)| s.track == track).unzip();
    let silent = Used { source: default, name: default.name(&tracks), state: State::Silent };
    Ok(Some(Fallback { wanted: Wanted { sources, tracks }, audio, silent }))
}

/// Takes the audio of every source of `w` out of the file and transcribes it ([`send_tracks`]).
fn transcribe_tracks(
    input: &Path,
    opts: &Options,
    client: &Client,
    rep: &Reporter,
    w: &Wanted,
    tmp: &Path,
    partial: Option<&Path>,
) -> Result<Transcribed> {
    let pb = extract_bar(opts);
    let audio = rep
        .watch(Stage::Extracting, &pb, || {
            audio::extract_sources(input, &w.tracks, &w.sources, Some(tmp), opts.audio, &pb, &opts.cancel)
        })
        .inspect_err(|_| pb.finish_and_clear())?;
    let secs: f64 = audio.iter().flatten().map(|a| a.audio.duration_s).sum();
    finish(opts, &pb, format!("extracted {} of {} audio tracks", fmt_dur(secs), w.sources.len()));
    if opts.audio_tracks == Choice::Default
        && audio.iter().flatten().all(|a| a.level.is_silent())
        && let Some(other) = loudest_other(input, opts, rep, tmp)?
    {
        return other.send(input, opts, client, rep, partial);
    }
    send_tracks(input, opts, client, rep, w, audio, partial)
}

/// Transcribes the `audio` of every source of `w` on its own, then makes one transcript of them. The finished ones
/// are kept in `partial` until the whole job is done, so a failure on the last track does not make anybody pay for
/// the first again.
fn send_tracks(
    input: &Path,
    opts: &Options,
    client: &Client,
    rep: &Reporter,
    w: &Wanted,
    audio: Vec<Result<audio::SourceAudio>>,
    partial: Option<&Path>,
) -> Result<Transcribed> {
    let mut done = Partial::read(partial, input, opts);
    let to_send = |s: &Source, a: &audio::SourceAudio| !a.level.is_silent() && done.get(*s).is_none();
    let total = w.sources.iter().zip(&audio).filter(|(s, a)| a.as_ref().is_ok_and(|a| to_send(s, a))).count();
    // Before anything is paid for: a track asked for by number that cannot be read.
    for (s, a) in w.sources.iter().zip(&audio) {
        if let Err(e) = a
            && !e.is::<audio::NoAudio>()
            && opts.audio_tracks != Choice::All
        {
            bail!("{}: {e:#}", s.name(&w.tracks));
        }
    }
    if !audio.iter().flatten().any(|a| !a.level.is_silent())
        && let Some(e) = audio.iter().filter_map(|a| a.as_ref().err()).find(|e| !e.is::<audio::NoAudio>())
    {
        bail!("no audio track can be read: {e:#}");
    }

    let mut sent = 0;
    let mut used = Vec::new();
    let mut parts = Vec::new();
    for (source, audio) in w.sources.iter().zip(audio) {
        let name = source.name(&w.tracks);
        let header_s = w.tracks.iter().find(|t| t.number == source.track).map_or(0.0, |t| t.start_s);
        let start_s = audio.as_ref().map_or(header_s, |a| a.start_s.max(header_s));
        let mut transcript = None;
        let state = match audio {
            Err(e) if e.is::<audio::NoAudio>() => State::Silent,
            Err(e) => {
                log::info!("{}: {name} left out: {e:#}", input.display());
                State::Unreadable
            }
            Ok(a) if a.level.is_silent() => State::Silent,
            Ok(a) => {
                say_kept(opts, &a.audio.path);
                match done.get(*source) {
                    Some(t) => {
                        transcript = Some(t.clone());
                        State::Reused
                    }
                    None => {
                        sent += 1;
                        rep.track(sent, total);
                        let t = send(&a.audio, opts, client, rep).with_context(|| match done.saved {
                            true => format!("{name} (the tracks finished before it are kept for the next run)"),
                            false => name.clone(),
                        })?;
                        done.add(*source, &t, total > 1);
                        transcript = Some(t);
                        State::Sent(a.audio.duration_s)
                    }
                }
            }
        };
        parts.push(Part {
            source: *source,
            name: name.clone(),
            start_ms: (start_s * 1000.0).round() as u64,
            state,
            transcript,
        });
        used.push(Used { source: *source, name, state });
    }
    let seconds: Vec<f64> =
        used.iter().filter_map(|u| if let State::Sent(s) = u.state { Some(s) } else { None }).collect();
    Ok(Transcribed {
        transcript: parts.iter().any(|p| p.transcript.is_some()).then(|| merge::merge(parts)),
        sent_s: (!seconds.is_empty()).then(|| seconds.iter().sum()),
        tracks: used,
    })
}

/// The tracks an earlier run of the same job finished before it failed.
struct Partial<'a> {
    path: Option<&'a Path>,
    /// The file and the settings the transcripts are of; others are not used.
    job: Value,
    tracks: serde_json::Map<String, Value>,
    /// The finished tracks are on disk.
    saved: bool,
}

impl<'a> Partial<'a> {
    fn read(path: Option<&'a Path>, input: &Path, opts: &Options) -> Self {
        let meta = std::fs::metadata(input).ok();
        let modified = meta.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok());
        let mut job = config(opts, "");
        job["client_reference_id"] = Value::Null;
        job["file_size"] = json!(meta.map(|m| m.len()));
        job["file_modified_ms"] = json!(modified.map(|d| d.as_millis() as u64));
        let saved = path
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|v| v["job"] == job);
        let tracks = saved.and_then(|v| v["tracks"].as_object().cloned()).unwrap_or_default();
        let saved = !tracks.is_empty();
        Self { path, job, tracks, saved }
    }

    fn get(&self, source: Source) -> Option<&Value> {
        self.tracks.get(&source.key())
    }

    /// Remembers a finished track, on disk when `more` are to come or others already wait there.
    fn add(&mut self, source: Source, transcript: &Value, more: bool) {
        let more = more || self.saved;
        self.tracks.insert(source.key(), transcript.clone());
        let Some(path) = self.path.filter(|_| more) else { return };
        let text = json!({"job": self.job, "tracks": self.tracks}).to_string();
        // Whole or not at all: half a file would lose the tracks it had before.
        let write = || -> Result<()> {
            let mut tmp = tempfile::NamedTempFile::new_in(
                path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")),
            )?;
            tmp.write_all(text.as_bytes())?;
            tmp.persist(path)?;
            Ok(())
        };
        match write() {
            Ok(()) => self.saved = true,
            Err(e) => log::warn!("cannot write {}: {e}", path.display()),
        }
    }
}

/// Removes the finished tracks of a failed run once a transcript has them all. Tracks that are paid for and in no
/// transcript yet stay.
fn drop_partial(path: &Path, used: &[Used]) {
    let Some(saved) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return;
    };
    let transcribed =
        |key: &str| used.iter().any(|u| u.source.key() == key && matches!(u.state, State::Sent(_) | State::Reused));
    if saved["tracks"].as_object().is_none_or(|t| t.keys().all(|k| transcribed(k))) {
        let _ = std::fs::remove_file(path);
    }
}

fn config(opts: &Options, file_id: &str) -> Value {
    soniox::transcription_config(
        &opts.model,
        file_id,
        &opts.languages,
        opts.strict_languages,
        opts.diarization,
        opts.context.as_deref(),
        &opts.reference,
    )
}

fn extract_bar(opts: &Options) -> ProgressBar {
    bar(opts, "extract", "{prefix} {msg:9} [{bar:30.cyan/blue}] {percent:>3}%  {elapsed}")
}

fn say_kept(opts: &Options, path: &Path) {
    if opts.keep_audio {
        let line = format!("  audio kept: {}", path.display());
        match &opts.progress {
            // A hidden draw target (no terminal, --quiet) would swallow the line.
            Some(m) if !m.is_hidden() => {
                let _ = m.println(line);
            }
            _ => eprintln!("{line}"),
        }
    }
}

/// Uploads `audio`, waits for the transcript and deletes both on Soniox.
fn send(audio: &audio::Extracted, opts: &Options, client: &Client, rep: &Reporter) -> Result<Value> {
    // Deletes the uploaded file and the transcription on drop, including on `?` returns below.
    let mut remote = RemoteGuard { client, file_id: None, transcription_id: None };
    if opts.cancel.is_cancelled() {
        return Err(Cancelled.into());
    }

    let pb = bar(opts, "upload", "{prefix} {msg:9} [{bar:30.cyan/blue}] {bytes}/{total_bytes}  {bytes_per_sec}");
    let file_id =
        rep.watch(Stage::Uploading, &pb, || client.upload(&audio.path, &pb)).inspect_err(|_| pb.finish_and_clear())?;
    remote.file_id = Some(file_id.clone());
    finish(opts, &pb, "uploaded".into());

    let id = client.create(&config(opts, &file_id))?;
    remote.transcription_id = Some(id.clone());

    let pb = bar(opts, "", "{prefix} {spinner} [{bar:30.cyan/blue}] {msg}  {elapsed}");
    pb.set_length(1000);
    pb.enable_steady_tick(Duration::from_millis(120));
    // Clears the spinner however this loop is left.
    let _clear = ClearOnDrop(&pb);
    let estimate = Estimate::new(audio.duration_s);
    rep.emit(Stage::Transcribing, Some(0.0), None, estimate.remaining());
    loop {
        if opts.cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        let st = client.status(&id)?;
        if st.status == "completed" {
            break;
        }
        // Wait out the poll interval in short slices, so the estimate keeps moving between status checks.
        let mut left = opts.poll;
        while !left.is_zero() {
            let slice = left.min(Duration::from_millis(250));
            if !opts.cancel.sleep(slice) {
                return Err(Cancelled.into());
            }
            left -= slice;
            let fraction = estimate.fraction();
            pb.set_position((fraction * 1000.0) as u64);
            pb.set_message(transcribing_text(fraction, &st.status));
            rep.emit(Stage::Transcribing, Some(fraction), Some(st.status.clone()), estimate.remaining());
        }
    }
    estimate.finish(audio.duration_s);
    rep.mark(Stage::Transcribing, 1.0);
    rep.mark(Stage::Downloading, 0.0);
    pb.set_message("downloading transcript");
    let transcript = client.transcript(&id)?;
    rep.mark(Stage::Downloading, 1.0);
    finish(opts, &pb, "transcribed".into());

    remote.cleanup();
    Ok(transcript)
}

/// Default .srt path: next to the input (or in `out_dir`), same name; `clip.soniox.json` -> `clip.srt`.
pub fn default_output(input: &Path, out_dir: Option<&Path>) -> PathBuf {
    let name = input.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let stem = strip_suffix(&name, ".soniox.json")
        .map(str::to_string)
        .unwrap_or_else(|| input.file_stem().map_or(name.clone(), |s| s.to_string_lossy().into_owned()));
    let dir = out_dir.map_or_else(|| input.parent().unwrap_or(Path::new(".")).to_path_buf(), Path::to_path_buf);
    dir.join(format!("{stem}.srt"))
}

/// The .srt base for an `-o` path given with any output extension: `clip.premiere.json` -> `clip.srt`.
pub fn output_base(path: &Path) -> PathBuf {
    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let stem = [
        ".premiere.json",
        ".soniox.json",
        ".words.json",
        ".srt",
        ".vtt",
        ".ass",
        ".capt",
        ".sbv",
        ".lrc",
        ".txt",
        ".ttml",
        ".adr.csv",
        ".ytt",
        ".json",
    ]
    .iter()
    .find_map(|s| strip_suffix(&name, s))
    .unwrap_or(&name);
    path.with_file_name(format!("{stem}.srt"))
}

fn strip_suffix<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = name.len().checked_sub(suffix.len())?;
    (name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(suffix) && cut > 0).then(|| &name[..cut])
}

/// A saved Soniox transcript rather than media.
pub fn is_transcript(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

/// "transcribing ~60% (est.), processing": Soniox gives no percentage, so it is an estimate.
fn transcribing_text(fraction: f32, status: &str) -> String {
    format!("transcribing ~{:.0}% (est.), {status}", fraction * 100.0)
}

fn bar(opts: &Options, msg: &str, template: &str) -> ProgressBar {
    let pb = attach(opts, ProgressBar::new(0).with_prefix(opts.prefix.clone()).with_message(msg.to_string()));
    pb.set_style(ProgressStyle::with_template(template).unwrap().progress_chars("=> "));
    pb
}

fn attach(opts: &Options, pb: ProgressBar) -> ProgressBar {
    match &opts.progress {
        Some(m) => m.add(pb),
        None => pb,
    }
}

/// Without a `MultiProgress` a finished stage stays on screen as a log line; with one it disappears (the caller
/// prints a result line).
fn finish(opts: &Options, pb: &ProgressBar, msg: String) {
    if opts.progress.is_some() {
        pb.finish_and_clear();
    } else {
        pb.finish_with_message(msg);
    }
}

struct ClearOnDrop<'a>(&'a ProgressBar);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        if !self.0.is_finished() {
            self.0.finish_and_clear();
        }
    }
}

fn fmt_dur(s: f64) -> String {
    let s = s.round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn fmt_size(p: &Path) -> String {
    let b = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) as f64;
    if b > 1e6 { format!("{:.1} MB", b / 1e6) } else { format!("{:.0} KB", b / 1e3) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transcribing_text_is_marked_as_an_estimate_and_keeps_the_status() {
        assert_eq!(transcribing_text(0.6, "processing"), "transcribing ~60% (est.), processing");
        assert_eq!(transcribing_text(0.95, "queued"), "transcribing ~95% (est.), queued");
    }
}

//! Audio tracks that are paid for and in no transcript yet: a job of several tracks that fails on a later one
//! leaves the finished ones in `clip.soniox.partial.json`, and the next run with the same settings uses them.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::job::{self, Options};
use crate::tracks::{Source, State, Used};

/// The finished tracks of one job, by [`Source::key`].
///
/// The file is `{"file": .., "jobs": [{"settings": .., "tracks": {"1": <transcript>}}]}`: tracks transcribed with
/// other settings wait next to each other, those of an older version of the media file are dropped.
pub(crate) struct Partial {
    path: PathBuf,
    /// Size and time of the media file.
    file: Value,
    settings: Value,
    tracks: Map<String, Value>,
}

impl Partial {
    /// What waits for the job `opts` on `input`, whose subtitles go to `output`.
    pub fn read(input: &Path, output: &Path, opts: &Options) -> Self {
        let meta = std::fs::metadata(input).ok();
        let modified = meta.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok());
        let mut settings = job::config(opts, "");
        // Another one with every run.
        settings["client_reference_id"] = Value::Null;
        let mut partial = Self {
            path: output.with_extension("soniox.partial.json"),
            file: json!({"size": meta.map(|m| m.len()), "modified_ms": modified.map(|d| d.as_millis() as u64)}),
            settings,
            tracks: Map::new(),
        };
        let own = partial.jobs().into_iter().find(|j| j["settings"] == partial.settings);
        partial.tracks = own.and_then(|j| j["tracks"].as_object().cloned()).unwrap_or_default();
        partial
    }

    /// Every job on disk that is of this media file.
    fn jobs(&self) -> Vec<Value> {
        let saved = std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        saved.filter(|v| v["file"] == self.file).and_then(|v| v["jobs"].as_array().cloned()).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn get(&self, source: Source) -> Option<&Value> {
        self.tracks.get(&source.key())
    }

    /// Keeps a finished track.
    pub fn add(&mut self, source: Source, transcript: &Value) {
        self.tracks.insert(source.key(), transcript.clone());
        self.save();
    }

    /// Forgets the tracks that are in a transcript now; the others stay.
    pub fn done(&mut self, used: &[Used]) {
        if self.is_empty() {
            return;
        }
        for u in used.iter().filter(|u| matches!(u.state, State::Sent(_) | State::Reused)) {
            self.tracks.remove(&u.source.key());
        }
        self.save();
    }

    fn save(&self) {
        let mut jobs = self.jobs();
        jobs.retain(|j| j["settings"] != self.settings);
        if !self.is_empty() {
            jobs.push(json!({"settings": self.settings, "tracks": self.tracks}));
        }
        let result = if jobs.is_empty() {
            std::fs::remove_file(&self.path).map_err(Into::into)
        } else {
            self.write(&json!({"file": self.file, "jobs": jobs}).to_string())
        };
        if let Err(e) = result {
            log::warn!("cannot update {}: {e:#}", self.path.display());
        }
    }

    /// Whole or not at all: half a file would lose the tracks it had before.
    fn write(&self, text: &str) -> Result<()> {
        let dir = self.path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(text.as_bytes())?;
        tmp.persist(&self.path)?;
        Ok(())
    }
}

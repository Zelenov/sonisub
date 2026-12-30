//! What the header of an MP4 / MOV file says about its audio tracks and the built-in decoder does not
//! tell: every audio track in file order (also those it cannot decode), name, language and where a track starts.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// One audio track of the header.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AudioTrack {
    /// The track's id in the file, the built-in decoder's too.
    pub id: u32,
    /// The sample format, `mp4a`, `lpcm`, `apac`...
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub duration_s: Option<f64>,
    /// How long after the start of the file the track begins (an empty edit).
    pub start_s: f64,
}

/// A header larger than this is not read: a broken size, not a real file.
const MAX_HEADER: u64 = 512 << 20;

/// The audio tracks of `input` in file order; `None` when it is not an MP4 / MOV file or its header is damaged.
pub(crate) fn audio_tracks(input: &Path) -> Option<Vec<AudioTrack>> {
    let moov = read_moov(&mut File::open(input).ok()?)?;
    let movie_scale = find(&moov, b"mvhd").and_then(|b| u32_at(b, if b.first() == Some(&1) { 20 } else { 12 }));
    Some(boxes(&moov).filter(|(kind, _)| kind == b"trak").filter_map(|(_, trak)| track(trak, movie_scale)).collect())
}

/// The `moov` box, wherever in the file it is.
fn read_moov(file: &mut File) -> Option<Vec<u8>> {
    let len = file.metadata().ok()?.len();
    let mut at = 0u64;
    let mut first = true;
    while at + 8 <= len {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head[..8]).ok()?;
        let kind: [u8; 4] = head[4..8].try_into().ok()?;
        // Not this kind of file: another container would be read as boxes of random sizes.
        if std::mem::take(&mut first) && !matches!(&kind, b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip") {
            return None;
        }
        let (size, header) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            0 => (len - at, 8),
            1 => {
                file.read_exact(&mut head[8..]).ok()?;
                (u64::from_be_bytes(head[8..].try_into().ok()?), 16)
            }
            n => (u64::from(n), 8),
        };
        if size < header {
            return None;
        }
        if &kind == b"moov" {
            let body = size - header;
            if body > MAX_HEADER {
                return None;
            }
            let mut out = Vec::new();
            file.take(body).read_to_end(&mut out).ok()?;
            return (out.len() as u64 == body).then_some(out);
        }
        at = at.checked_add(size)?;
    }
    None
}

/// The boxes inside `data`: kind and content. Stops at the first broken one.
fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let size = u32_at(rest, 0)? as usize;
        let kind = rest.get(4..8)?;
        let (size, header) = match size {
            0 => (rest.len(), 8),
            1 => (usize::try_from(u64_at(rest, 8)?).ok()?, 16),
            n => (n, 8),
        };
        let body = rest.get(header..size)?;
        rest = &rest[size..];
        Some((kind, body))
    })
}

fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| k == kind).map(|(_, b)| b)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn track(trak: &[u8], movie_scale: Option<u32>) -> Option<AudioTrack> {
    let mdia = find(trak, b"mdia")?;
    if find(mdia, b"hdlr")?.get(8..12)? != b"soun" {
        return None;
    }
    let tkhd = find(trak, b"tkhd")?;
    let id = u32_at(tkhd, if tkhd.first() == Some(&1) { 20 } else { 12 })?;
    let mdhd = find(mdia, b"mdhd")?;
    // Version 1 has 64-bit times and duration.
    let (scale, duration, language) = if mdhd.first() == Some(&1) {
        (u32_at(mdhd, 20), u64_at(mdhd, 24).filter(|d| *d != u64::MAX), mdhd.get(32..34))
    } else {
        (u32_at(mdhd, 12), u32_at(mdhd, 16).filter(|d| *d != u32::MAX).map(u64::from), mdhd.get(20..22))
    };
    let duration_s = duration.zip(scale).filter(|(d, s)| *d > 0 && *s > 0).map(|(d, s)| d as f64 / f64::from(s));
    let codec = find(mdia, b"minf")
        .and_then(|b| find(b, b"stbl"))
        .and_then(|b| find(b, b"stsd"))
        .and_then(|b| b.get(12..16))
        .map_or_else(|| "?".into(), |c| String::from_utf8_lossy(c).trim().to_string());
    let start_s = find(trak, b"edts")
        .and_then(|b| find(b, b"elst"))
        .zip(movie_scale.filter(|s| *s > 0))
        .map_or(0.0, |(elst, scale)| empty_edit(elst) as f64 / f64::from(scale));
    Some(AudioTrack {
        id,
        codec,
        language: language.and_then(|l| language_code(u16::from_be_bytes([l[0], l[1]]))),
        title: find(trak, b"udta").and_then(title),
        duration_s,
        start_s,
    })
}

/// The length of the empty edits an edit list begins with, in units of the movie: the track is silent until then.
fn empty_edit(elst: &[u8]) -> u64 {
    let long = elst.first() == Some(&1);
    let count = u32_at(elst, 4).unwrap_or(0) as usize;
    let mut total = 0u64;
    for i in 0..count {
        let edit = if long {
            u64_at(elst, 8 + i * 20).zip(u64_at(elst, 16 + i * 20).map(|t| t == u64::MAX))
        } else {
            u32_at(elst, 8 + i * 12).map(u64::from).zip(u32_at(elst, 12 + i * 12).map(|t| t == u32::MAX))
        };
        match edit {
            Some((duration, true)) => total = total.saturating_add(duration),
            _ => break,
        }
    }
    total
}

/// `eng` from its 15 packed bits; `None` for "undetermined" and for QuickTime's old numbered languages.
fn language_code(packed: u16) -> Option<String> {
    let code: String = [10, 5, 0].iter().map(|s| char::from((packed >> s & 0x1f) as u8 + 0x60)).collect();
    (code.chars().all(|c| c.is_ascii_lowercase()) && code != "und").then_some(code)
}

/// The track's name: `name` (plain text), or QuickTime's `©nam` (a length and a language before the text).
fn title(udta: &[u8]) -> Option<String> {
    let text = find(udta, b"name").or_else(|| find(udta, b"\xa9nam").and_then(|b| b.get(4..)))?;
    let text: String = String::from_utf8_lossy(text).chars().filter(|c| !c.is_control()).collect();
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    fn scan(file: &[u8]) -> Option<Vec<AudioTrack>> {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("x.mp4");
        std::fs::write(&path, file).unwrap();
        audio_tracks(&path)
    }

    #[test]
    fn languages_are_unpacked() {
        let pack = |s: &[u8; 3]| s.iter().fold(0u16, |n, c| n << 5 | u16::from(c - 0x60));
        assert_eq!(language_code(pack(b"rus")).as_deref(), Some("rus"));
        assert_eq!(language_code(pack(b"und")), None);
        assert_eq!(language_code(0), None, "QuickTime's English");
        assert_eq!(language_code(0x7fff), None);
    }

    #[test]
    fn an_empty_edit_is_the_start_of_the_track_in_both_versions() {
        let entry = |d: u32, t: i32| [&d.to_be_bytes()[..], &t.to_be_bytes(), &[0, 1, 0, 0]].concat();
        let v0 = [&[0; 4][..], &2u32.to_be_bytes(), &entry(1500, -1), &entry(9000, 1024)].concat();
        assert_eq!(empty_edit(&v0), 1500);
        let v1 =
            [&[1, 0, 0, 0][..], &1u32.to_be_bytes(), &700u64.to_be_bytes(), &(-1i64).to_be_bytes(), &[0; 4]].concat();
        assert_eq!(empty_edit(&v1), 700);
        // A normal edit (the encoder's priming cut off) is no silence.
        let plain = [&[0; 4][..], &1u32.to_be_bytes(), &entry(9000, 1024)].concat();
        assert_eq!(empty_edit(&plain), 0);
        // More entries promised than there are.
        assert_eq!(empty_edit(&[0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]), 0);
    }

    #[test]
    fn broken_and_foreign_files_give_nothing_and_do_not_panic() {
        assert_eq!(scan(b""), None);
        assert_eq!(scan(b"RIFF____WAVEfmt "), None);
        assert_eq!(scan(&boxed(b"ftyp", b"isom")), None);
        // A size smaller than its own header, and a header that promises more than the file has.
        assert_eq!(scan(b"\0\0\0\x04moov"), None);
        assert_eq!(scan(b"\0\0\xff\xffmoovabc"), None);
        assert_eq!(scan(&boxed(b"moov", &boxed(b"trak", b"junk"))), Some(vec![]));
        let real = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/silence.m4a")).unwrap();
        assert_eq!(scan(&real).unwrap().len(), 1);
        for cut in (0..real.len()).step_by(7) {
            let _ = scan(&real[..cut]);
        }
        // Every byte of the header wrong once.
        for at in 0..real.len() {
            let mut bad = real.clone();
            bad[at] = 0xff;
            let _ = scan(&bad);
        }
    }
}

//! Transcripts of several tracks of one file made one: speakers named by track, speech two microphones
//! heard marked, everything in order of time.
//!
//! The result is a transcript like Soniox's (`tokens`), so every reader of one takes it, with two additions:
//! `sonisub_tracks` lists the tracks it is made of and whose speakers are whose, and a token of the worse
//! copy of a word heard twice has `duplicate: true`.

use captions::Word;
use captions::capt::Doc;
use serde_json::{Value, json};

use crate::soniox::{self, DUPLICATE};
use crate::tracks::{Source, State, Used};

/// Where a transcript says which tracks it is made of.
const TRACKS: &str = "sonisub_tracks";
/// A word two microphones heard starts at almost the same time on both; a quick answer that repeats the word
/// ("Ready?" "Ready.") starts later than this.
const SLACK_MS: u64 = 200;
/// A silence longer than this ends an utterance.
const PAUSE_MS: u64 = 2000;
/// Other people's speech goes between two phrases of a sentence, never into one: a phrase ends at
/// punctuation, at a pause this long...
const BREATH_MS: u64 = 300;
/// ...or when it gets this long.
const PHRASE_MS: u64 = 4000;

/// One track's part in a transcript.
pub(crate) struct Part {
    pub used: Used,
    /// How much later than the file the track starts.
    pub start_ms: u64,
    /// `None`: silent or unreadable, nothing was sent.
    pub transcript: Option<Value>,
}

/// A word of one track, with the tokens it is made of.
struct Heard {
    word: Word,
    tokens: Vec<Value>,
    /// The key words are compared by: lower case, without punctuation. Empty for a lone dash.
    key: String,
    /// Goes on from the word before it without a space: text of a language that has none.
    glued: bool,
    duplicate: bool,
    /// Its speaker's number in the merged transcript.
    voice: Option<usize>,
}

/// One transcript from `parts` (at least one of them transcribed). A single part stays as Soniox gave it, its
/// times moved to the file's; several get numbered speakers of their own per track.
pub(crate) fn merge(parts: Vec<Part>) -> Value {
    let several = parts.len() > 1;
    let mut record = Vec::new();
    let mut tracks: Vec<(usize, Vec<Heard>)> = Vec::new();
    let mut single = None;
    let mut id = None;
    for (i, p) in parts.into_iter().enumerate() {
        record.push(entry(&p.used, several));
        let Some(mut t) = p.transcript else { continue };
        shift(&mut t, p.start_ms);
        if several {
            id = id.or_else(|| t["id"].as_str().map(str::to_string));
            tracks.push((i, heard(&t)));
        } else {
            single = Some(t);
        }
    }
    if let Some(mut t) = single {
        t[TRACKS] = json!(record);
        return t;
    }

    mark_duplicates(&mut tracks);
    number_speakers(&mut tracks, &mut record);
    let mut text = String::new();
    let mut tokens = Vec::new();
    for mut w in in_order(tracks) {
        if !w.duplicate {
            text.push_str(if text.is_empty() { "" } else { " " });
            text.push_str(&w.word.text);
        }
        for t in &mut w.tokens {
            t["speaker"] = json!(w.voice.map(|n| n.to_string()));
            if w.duplicate {
                t[DUPLICATE] = json!(true);
            }
        }
        // The word before it is another one now: a space tells them apart.
        if !w.glued {
            let first = w.tokens[0]["text"].as_str().unwrap_or_default().trim_start().to_string();
            w.tokens[0]["text"] = json!(format!(" {first}"));
        }
        tokens.append(&mut w.tokens);
    }
    let mut out = json!({"text": text, "tokens": tokens, TRACKS: record});
    if let Some(id) = id {
        out["id"] = json!(id);
    }
    out
}

/// One line of [`TRACKS`].
fn entry(used: &Used, several: bool) -> Value {
    let mut entry = used.source.json();
    if several {
        entry["name"] = json!(used.name);
    }
    match used.state {
        State::Silent => entry["silent"] = json!(true),
        State::Unreadable => entry["unreadable"] = json!(true),
        State::Sent(_) | State::Reused => {}
    }
    entry
}

/// Notes in a transcript without speech which tracks were listened to; nothing for the default track alone.
pub(crate) fn record(transcript: &mut Value, tracks: &[Used]) {
    if !tracks.is_empty() {
        let list: Vec<Value> = tracks.iter().map(|t| entry(t, tracks.len() > 1)).collect();
        transcript[TRACKS] = json!(list);
    }
}

fn shift(transcript: &mut Value, ms: u64) {
    if ms == 0 {
        return;
    }
    for t in transcript["tokens"].as_array_mut().into_iter().flatten() {
        for key in ["start_ms", "end_ms"] {
            if let Some(at) = t[key].as_u64() {
                t[key] = json!(at + ms);
            }
        }
    }
}

fn heard(transcript: &Value) -> Vec<Heard> {
    let mut out = Vec::new();
    for tokens in soniox::word_tokens(transcript) {
        for (i, tokens) in tokens.chunk_by(|a, b| !breaks_between(a, b)).enumerate() {
            let word = Word::from(&soniox::spoken_word(tokens));
            let key = word.text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
            let tokens = tokens.iter().map(|t| (*t).clone()).collect();
            out.push(Heard { word, key, glued: i > 0, tokens, duplicate: false, voice: None });
        }
    }
    out
}

/// Whether a "word" of a language written without spaces (a whole speech, then) is cut between these tokens: at
/// the end of a sentence or at a pause.
fn breaks_between(a: &Value, b: &Value) -> bool {
    let text = |t: &Value| t["text"].as_str().unwrap_or_default().trim().to_string();
    // Letters without upper and lower case; a hesitation inside a Latin or Cyrillic word is no break.
    let no_case = |s: &str| s.chars().any(|c| c.is_alphabetic() && !c.is_lowercase() && !c.is_uppercase());
    let ms = |t: &Value, key: &str| t[key].as_u64().unwrap_or(0);
    text(a).ends_with(['。', '！', '？'])
        || no_case(&text(b)) && ms(b, "start_ms").saturating_sub(ms(a, "end_ms")) > BREATH_MS
}

/// For every word its utterance: one voice, up to the end of a sentence or a long silence.
fn utterances(words: &[Heard]) -> Vec<usize> {
    let mut n = 0;
    let mut out = Vec::with_capacity(words.len());
    for (i, w) in words.iter().enumerate() {
        if let Some(prev) = i.checked_sub(1).map(|p| &words[p].word)
            && (prev.speaker != w.word.speaker || ends_sentence(&prev.text) || pause(prev, &w.word) > PAUSE_MS)
        {
            n += 1;
        }
        out.push(n);
    }
    out
}

fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', '»', '”', '’', ')']).ends_with(['.', '!', '?', '…', '。', '！', '？'])
}

fn pause(a: &Word, b: &Word) -> u64 {
    b.start.saturating_sub(a.end)
}

/// Marks the worse copy of speech that two tracks heard. Words match when they are the same and start
/// together. Which copy stays is decided for a whole utterance, by the mean confidence of its matching words, so a
/// sentence does not jump between two speakers. A word only one track heard always stays.
fn mark_duplicates(tracks: &mut [(usize, Vec<Heard>)]) {
    for b in 1..tracks.len() {
        for a in 0..b {
            let (left, right) = tracks.split_at_mut(b);
            let (a, b) = (&mut left[a].1, &mut right[0].1);
            let (ua, ub) = (utterances(a), utterances(b));
            let pairs = matches(a, b);
            let mut from = 0;
            for i in 1..=pairs.len() {
                let same = |x: (usize, usize), y: (usize, usize)| (ua[x.0], ub[x.1]) == (ua[y.0], ub[y.1]);
                if i < pairs.len() && same(pairs[i], pairs[from]) {
                    continue;
                }
                let run = &pairs[from..i];
                from = i;
                let sum = |f: &dyn Fn(&(usize, usize)) -> f64| run.iter().map(f).sum::<f64>();
                // Equally good: the first track's.
                let keep_a = sum(&|p| a[p.0].word.confidence) >= sum(&|p| b[p.1].word.confidence);
                for (x, y) in run {
                    if keep_a { b[*y].duplicate = true } else { a[*x].duplicate = true }
                }
            }
        }
    }
}

/// Pairs of the same word at the same time, each word at most once, in order on both sides.
fn matches(a: &[Heard], b: &[Heard]) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    // The first word of `b` that may still match.
    let mut next = 0;
    for (i, x) in a.iter().enumerate() {
        if x.duplicate || x.key.is_empty() {
            continue;
        }
        while next < b.len() && b[next].word.start + SLACK_MS < x.word.start {
            next += 1;
        }
        let best = b[next..]
            .iter()
            .enumerate()
            .take_while(|(_, y)| y.word.start <= x.word.start + SLACK_MS)
            .filter(|(_, y)| !y.duplicate && y.key == x.key)
            .min_by_key(|(_, y)| y.word.start.abs_diff(x.word.start));
        if let Some((j, _)) = best {
            pairs.push((i, next + j));
            next += j + 1;
        }
    }
    pairs
}

/// Gives every voice of every track a number of its own, and notes in `record` which are whose. Voices of
/// which only duplicates are left come last, so they leave no hole in the numbers people see.
fn number_speakers(tracks: &mut [(usize, Vec<Heard>)], record: &mut [Value]) {
    let mut n = 0;
    for duplicates_too in [false, true] {
        for (i, words) in tracks.iter_mut() {
            while let Some(at) = words.iter().position(|w| w.voice.is_none() && (duplicates_too || !w.duplicate)) {
                n += 1;
                let voice = words[at].word.speaker.clone();
                for w in words.iter_mut().filter(|w| w.word.speaker == voice) {
                    w.voice = Some(n);
                }
                match record[*i]["speakers"].as_array_mut() {
                    Some(list) => list.push(json!(n.to_string())),
                    None => record[*i]["speakers"] = json!([n.to_string()]),
                }
            }
        }
    }
}

/// The words of all tracks, phrase by phrase in order of time.
fn in_order(tracks: Vec<(usize, Vec<Heard>)>) -> Vec<Heard> {
    let mut phrases: Vec<Vec<Heard>> = Vec::new();
    for (_, words) in tracks {
        let mut phrase: Vec<Heard> = Vec::new();
        for w in words {
            if let (Some(first), Some(last)) = (phrase.first(), phrase.last())
                // A hidden copy must not decide where the words after it go.
                && (last.voice != w.voice
                    || last.duplicate != w.duplicate
                    || last.word.text.ends_with(|c: char| !c.is_alphanumeric())
                    || pause(&last.word, &w.word) > BREATH_MS
                    || w.word.end.saturating_sub(first.word.start) > PHRASE_MS)
            {
                phrases.push(std::mem::take(&mut phrase));
            }
            phrase.push(w);
        }
        phrases.push(phrase);
    }
    phrases.retain(|p| !p.is_empty());
    phrases.sort_by_key(|p| p[0].word.start);
    phrases.into_iter().flatten().collect()
}

/// Which tracks `transcript` was made from; `None` when it does not say (the file's default track).
pub(crate) fn made_from(transcript: &Value) -> Option<Vec<Source>> {
    transcript[TRACKS].as_array().map(|list| list.iter().filter_map(Source::from_json).collect())
}

/// Whether the tracks of `transcript` are told apart as speakers.
pub(crate) fn has_several(transcript: &Value) -> bool {
    made_from(transcript).is_some_and(|s| s.len() > 1)
}

/// Makes the copies of speech heard twice count like any other word.
pub(crate) fn keep_duplicates(transcript: &mut Value) {
    for t in transcript["tokens"].as_array_mut().into_iter().flatten() {
        if let Some(t) = t.as_object_mut() {
            t.remove(DUPLICATE);
        }
    }
}

/// Between a track's name and the number of a voice, when several are heard on it.
const VOICE: &str = " - speaker ";

/// Puts the tracks into the header of `doc`, made from `transcript`: every speaker line gets `track:2` (and
/// `channel:1`). With several tracks also a name, and the file a line `tracks:1,2,3` of all that were chosen, the
/// silent ones too, so [`rename_tracks`] can count them later.
pub(crate) fn name_tracks(doc: &mut Doc, transcript: &Value) {
    let record = transcript[TRACKS].as_array().map(Vec::as_slice).unwrap_or_default();
    let several = record.len() > 1;
    if several {
        let all = record.iter().filter_map(Source::from_json).map(Source::key).collect();
        doc.other.push((HEADER.into(), all));
    }
    for entry in record {
        let Some(source) = Source::from_json(entry) else { continue };
        let place = |id: &str| entry["speakers"].as_array()?.iter().position(|s| s.as_str() == Some(id));
        // Only voices that say something: a track with one of them is that person.
        let voices = doc.speakers.iter().filter(|s| place(&s.id).is_some()).count();
        for s in &mut doc.speakers {
            if several {
                let Some(voice) = place(&s.id) else { continue };
                let name = entry["name"].as_str().unwrap_or("Track");
                s.name = Some(if voices > 1 { format!("{name}{VOICE}{}", voice + 1) } else { name.to_string() });
            }
            s.other.push(("track".into(), vec![source.track.to_string()]));
            if let Some(c) = source.channel {
                s.other.push(("channel".into(), vec![c.to_string()]));
            }
        }
    }
}

/// The header line of a CAPT file made from several tracks.
const HEADER: &str = "tracks";

/// Whether a CAPT file was made from several tracks.
pub(crate) fn is_of_several(doc: &Doc) -> bool {
    doc.other.iter().any(|(k, _)| k == HEADER)
}

/// Gives the tracks of a file made from several ([`name_tracks`]) the `names` in their order: the first name is the
/// first track's, silent or not, whoever and however many are heard on it. `false`: the file is of one track.
pub(crate) fn rename_tracks(doc: &mut Doc, names: &[String]) -> bool {
    let Some(tracks) = doc.other.iter().find(|(k, _)| k == HEADER).map(|(_, v)| v.clone()) else { return false };
    for s in &mut doc.speakers {
        let value = |key: &str| s.other.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.first());
        let Some(track) = value("track") else { continue };
        let key = value("channel").map_or(track.clone(), |c| format!("{track}.{c}"));
        let name = tracks.iter().position(|t| *t == key).and_then(|i| names.get(i)).map(|n| n.trim());
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            let voice =
                s.name.as_deref().and_then(|n| n.rsplit_once(VOICE)).filter(|(_, n)| n.parse::<usize>().is_ok());
            let voice = voice.map(|(_, n)| format!("{VOICE}{n}")).unwrap_or_default();
            s.name = Some(format!("{name}{voice}"));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transcript of words `(text, start, end, speaker, confidence)`.
    fn transcript(words: &[(&str, u64, u64, &str, f64)]) -> Value {
        let tokens: Vec<Value> = words
            .iter()
            .enumerate()
            .map(|(i, (text, start, end, speaker, confidence))| {
                let text = if i == 0 { text.to_string() } else { format!(" {text}") };
                json!({"text": text, "start_ms": start, "end_ms": end, "speaker": speaker, "confidence": confidence})
            })
            .collect();
        json!({"id": "t", "text": "", "tokens": tokens})
    }

    fn part(track: usize, transcript: Option<Value>) -> Part {
        let source = Source { track, channel: None };
        let state = if transcript.is_some() { State::Sent(1.0) } else { State::Silent };
        Part { used: Used { source, name: format!("Track {track}"), state }, start_ms: 0, transcript }
    }

    /// "1:hello 2:yes": the words a reader of the result gets.
    fn read(t: &Value) -> String {
        let words = soniox::words(t);
        words
            .iter()
            .map(|w| format!("{}:{}", w.speaker.as_deref().unwrap_or("-"), w.text))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn names(t: &Value) -> Vec<String> {
        let mut doc = soniox::capt(t);
        name_tracks(&mut doc, t);
        doc.speakers.iter().map(|s| format!("{} {}", s.id, s.name.as_deref().unwrap_or("-"))).collect()
    }

    #[test]
    fn different_speech_is_all_kept_phrase_by_phrase_in_order_of_time() {
        let a = transcript(&[
            ("When", 0, 200, "1", 0.9),
            ("I", 250, 300, "1", 0.9),
            ("came,", 350, 700, "1", 0.9),
            ("it", 1500, 1600, "1", 0.9),
            ("rained.", 1650, 2000, "1", 0.9),
        ]);
        let b = transcript(&[("Really?", 600, 1000, "1", 0.9), ("Yes.", 5000, 5300, "1", 0.9)]);
        let t = merge(vec![part(1, Some(a)), part(2, Some(b))]);
        assert_eq!(read(&t), "1:When 1:I 1:came, 2:Really? 1:it 1:rained. 2:Yes.");
        assert_eq!(names(&t), ["1 Track 1", "2 Track 2"]);
        assert_eq!(t["text"], "When I came, Really? it rained. Yes.");
    }

    #[test]
    fn speech_two_microphones_heard_is_kept_once_whole_from_the_surer_one() {
        let good = [("Hello", 100, 400, "1", 0.95), ("there,", 450, 700, "1", 0.6), ("Bob.", 750, 1000, "1", 0.95)];
        // The other microphone, 90 ms late: one word it is surer of, one it misheard is not a copy.
        let bleed = [("hello", 190, 480, "2", 0.5), ("There", 540, 790, "2", 0.8), ("Bob.", 840, 1090, "2", 0.4)];
        let own = [("Hi.", 2000, 2300, "1", 0.9)];
        let second = [&bleed[..], &own[..]].concat();
        for (parts, expect) in [
            (vec![transcript(&good), transcript(&second)], "1:Hello 1:there, 1:Bob. 2:Hi."),
            (vec![transcript(&second), transcript(&good)], "2:Hello 2:there, 2:Bob. 1:Hi."),
        ] {
            let t = merge(parts.into_iter().enumerate().map(|(i, t)| part(i + 1, Some(t))).collect());
            assert_eq!(read(&t), expect);
            // The voice of the bleed is not a second speaker of the track.
            let mut got = names(&t);
            got.sort();
            assert_eq!(got, ["1 Track 1", "2 Track 2"]);

            let mut all = t.clone();
            keep_duplicates(&mut all);
            assert_eq!(soniox::words(&all).len(), 7, "nothing is lost for good");
            assert!(names(&all).iter().any(|n| n.starts_with("3 Track") && n.ends_with("- speaker 2")), "{all}");
        }
    }

    #[test]
    fn the_same_word_at_another_time_or_twice_is_no_copy() {
        let a = transcript(&[("No", 0, 300, "1", 0.9), ("no", 350, 600, "1", 0.9), ("no.", 650, 900, "1", 0.9)]);
        let later = transcript(&[("No.", 3000, 3300, "1", 0.5)]);
        assert_eq!(read(&merge(vec![part(1, Some(a.clone())), part(2, Some(later))])), "1:No 1:no 1:no. 2:No.");
        // One copy takes away one word, not all three.
        let once = transcript(&[("no", 360, 610, "1", 0.95)]);
        assert_eq!(soniox::words(&merge(vec![part(1, Some(a)), part(2, Some(once))])).len(), 3);
    }

    #[test]
    fn a_hidden_copy_does_not_pull_an_answer_before_the_question() {
        let bob = [("what", 1020, 1200, "1", 0.9), ("do", 1220, 1300, "1", 0.9), ("you think", 1320, 1800, "1", 0.9)];
        let bleed = [("what", 1000, 1190, "1", 0.4), ("do", 1200, 1290, "1", 0.4), ("you think", 1300, 1790, "1", 0.4)];
        let anna = [&bleed[..], &[("I agree.", 1880, 2300, "1", 0.9)]].concat();
        let t = merge(vec![part(1, Some(transcript(&anna))), part(2, Some(transcript(&bob)))]);
        assert_eq!(read(&t), "2:what 2:do 2:you think 1:I agree.");
        assert_eq!(t["text"], "what do you think I agree.");
    }

    #[test]
    fn a_quick_answer_with_the_same_word_is_no_copy() {
        let a = transcript(&[("Ready?", 1000, 1400, "1", 0.9)]);
        let b = transcript(&[("Ready.", 1580, 1950, "1", 0.5)]);
        assert_eq!(read(&merge(vec![part(1, Some(a)), part(2, Some(b))])), "1:Ready? 2:Ready.");
    }

    #[test]
    fn text_without_spaces_is_told_in_order_too() {
        let zh = |words: &[(&str, u64, u64)]| {
            let tokens: Vec<Value> = words
                .iter()
                .map(|(t, s, e)| json!({"text": t, "start_ms": s, "end_ms": e, "speaker": "1", "language": "zh"}))
                .collect();
            json!({"id": "t", "tokens": tokens})
        };
        let a = zh(&[("你", 0, 200), ("好", 200, 400), ("再", 10_000, 10_400), ("见。", 10_400, 10_800)]);
        let b = zh(&[("喂", 3000, 3300)]);
        assert_eq!(read(&merge(vec![part(1, Some(a.clone())), part(2, Some(b))])), "1:你好 2:喂 1:再见。");
        // Nothing in between: together as Soniox gave it.
        assert_eq!(read(&merge(vec![part(1, Some(a)), part(2, None)])), "1:你好再见。");
    }

    #[test]
    fn voices_of_one_track_stay_apart() {
        let a = transcript(&[("One.", 0, 300, "1", 0.9), ("Two.", 400, 700, "2", 0.9)]);
        let b = transcript(&[("Three.", 1000, 1300, "1", 0.9)]);
        let t = merge(vec![part(1, Some(a)), part(3, Some(b))]);
        assert_eq!(names(&t), ["1 Track 1 - speaker 1", "2 Track 1 - speaker 2", "3 Track 3"]);
        let mut doc = soniox::capt(&t);
        // A stray voice on the first track does not take the second one's name.
        name_tracks(&mut doc, &t);
        assert!(rename_tracks(&mut doc, &["Anna".into(), "Bob".into()]));
        let given: Vec<_> = doc.speakers.iter().map(|s| s.name.clone().unwrap()).collect();
        assert_eq!(given, ["Anna - speaker 1", "Anna - speaker 2", "Bob"]);
        let mut doc = soniox::capt(&t);
        name_tracks(&mut doc, &t);
        let text = doc.write();
        assert!(text.contains("speaker:3 name:\"Track 3\" track:3"), "{text}");
        assert_eq!(Doc::parse(&text).unwrap().write(), text, "a render keeps the tracks");
    }

    #[test]
    fn a_track_that_starts_later_is_moved_and_a_silent_one_is_noted() {
        let mut late = part(2, Some(transcript(&[("Late.", 100, 400, "1", 0.9)])));
        late.start_ms = 2000;
        let t = merge(vec![part(1, None), late]);
        assert_eq!(soniox::words(&t)[0].start, 2100);
        assert_eq!(made_from(&t).unwrap().len(), 2);
        assert_eq!(t[TRACKS][0], json!({"track": 1, "name": "Track 1", "silent": true}));
        assert_eq!(names(&t), ["1 Track 2"]);
    }

    #[test]
    fn a_single_track_stays_as_soniox_gave_it() {
        let given = transcript(&[("One.", 0, 300, "1", 0.9), ("Two.", 400, 700, "2", 0.9)]);
        let mut t = merge(vec![part(2, Some(given.clone()))]);
        assert_eq!(names(&t), ["1 -", "2 -"]);
        t.as_object_mut().unwrap().remove(TRACKS);
        assert_eq!(t, given);
    }

    #[test]
    fn without_diarization_a_track_is_one_speaker() {
        let mut a = transcript(&[("One.", 0, 300, "1", 0.9)]);
        a["tokens"][0].as_object_mut().unwrap().remove("speaker");
        let t = merge(vec![part(1, Some(a.clone())), part(2, Some(transcript(&[("Two.", 400, 700, "1", 0.9)])))]);
        assert_eq!(read(&t), "1:One. 2:Two.");
    }
}

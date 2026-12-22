//! Lyrics from lrclib.net (with times) or lyrics.ovh (plain), and the edits that keep the times right after a cut or a speed change.
use crate::net;
use anyhow::Result;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const API: &str = "https://lrclib.net/api";
static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(\d+):(\d+(?:\.\d+)?)\]").unwrap());
static EXTRA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*[\(\[][^\)\]]*(feat|ft\.|official|video|audio|lyrics?|testo|remaster|hd|4k|taglio)[^\)\]]*[\)\]]").unwrap());
static ENDING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+-\s+(remaster(ed)?|live|radio edit).*$").unwrap());
static OTHERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i),|&| feat\.? | ft\.? | x ").unwrap());

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lyrics { pub plain: String, pub synced: String }
#[derive(Clone, Debug)]
pub struct Candidate { pub title: String, pub artist: String, pub album: String, pub duration: f64, pub lyrics: Lyrics }

fn encoded(text: &str) -> String { text.bytes().map(|byte| if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect() }
pub fn clean_title(title: &str) -> String { ENDING.replace(&EXTRA.replace_all(title, ""), "").trim().to_owned() }
pub fn main_artist(artist: &str) -> String { OTHERS.split(artist).next().unwrap_or("").trim().to_owned() }
pub fn default_query(title: &str, artist: &str) -> String { format!("{} {}", main_artist(artist), clean_title(title)).trim().to_owned() }

/// "Not there" is None; an error means that the service does not answer.
fn ask(url: &str) -> Result<Option<Value>> {
    for turn in 0u64.. {
        match net::get_json(url) {
            Ok(value) => return Ok(Some(value)),
            Err(error) => match error.downcast_ref::<ureq::Error>() {
                Some(ureq::Error::StatusCode(404)) => return Ok(None),
                Some(ureq::Error::StatusCode(400..=403)) => return Err(error),
                _ if turn >= 2 => return Err(error),
                _ => std::thread::sleep(std::time::Duration::from_millis(1200 * (turn + 1))),
            },
        }
    }
    unreachable!()
}
fn pick(item: &Value) -> Option<Lyrics> {
    if item["instrumental"].as_bool() == Some(true) { return Some(Lyrics { plain: "[Strumentale]".into(), synced: String::new() }); }
    let text = |key: &str| item[key].as_str().unwrap_or("").trim().to_owned();
    let (mut plain, synced) = (text("plainLyrics"), text("syncedLyrics"));
    if plain.is_empty() && !synced.is_empty() { plain = plain_from(&synced); }
    (!plain.is_empty()).then_some(Lyrics { plain, synced })
}

pub fn fetch(title: &str, artist: &str, album: &str, duration: f64) -> Result<Option<Lyrics>> {
    let first = lrclib(title, artist, album, duration);
    if let Ok(Some(found)) = first { return Ok(Some(found)); }
    let (title, artist) = (clean_title(title), main_artist(artist));
    if !title.is_empty() && !artist.is_empty() && let Ok(Some(found)) = ask(&format!("https://api.lyrics.ovh/v1/{}/{}", encoded(&artist), encoded(&title))) {
        let text = found["lyrics"].as_str().unwrap_or("");
        let text = if text.starts_with("Paroles de la chanson") { text.split_once('\n').map_or("", |parts| parts.1) } else { text }.trim();
        if !text.is_empty() { return Ok(Some(Lyrics { plain: text.replace("\r\n", "\n"), synced: String::new() })); }
    }
    first
}
fn lrclib(title: &str, artist: &str, album: &str, duration: f64) -> Result<Option<Lyrics>> {
    let (title, artist) = (clean_title(title), main_artist(artist));
    if !title.is_empty() && !artist.is_empty() {
        let short = format!("{API}/get?track_name={}&artist_name={}", encoded(&title), encoded(&artist));
        if !album.is_empty() || duration > 0.0 {
            let mut full = short.clone();
            if !album.is_empty() { full += &format!("&album_name={}", encoded(album)); }
            if duration > 0.0 { full += &format!("&duration={}", duration.round() as i64); }
            if let Some(found) = ask(&full)?.as_ref().and_then(pick) { return Ok(Some(found)); }
        }
        if let Some(found) = ask(&short)?.as_ref().and_then(pick) { return Ok(Some(found)); }
    }
    let near = |candidate: &Candidate| duration <= 0.0 || candidate.duration <= 0.0 || (candidate.duration - duration).abs() <= 20.0;
    Ok(search(&format!("{artist} {title}"), duration)?.into_iter().take(5).find(near).map(|candidate| candidate.lyrics))
}
/// Songs with times first, then the ones with the closest length.
pub fn search(query: &str, duration: f64) -> Result<Vec<Candidate>> {
    let found = ask(&format!("{API}/search?q={}", encoded(query.trim())))?.unwrap_or_default();
    let text = |item: &Value, key: &str| item[key].as_str().unwrap_or("").to_owned();
    let mut list: Vec<Candidate> = found.as_array().into_iter().flatten().filter_map(|item| Some(Candidate { title: text(item, "trackName"), artist: text(item, "artistName"), album: text(item, "albumName"), duration: item["duration"].as_f64().unwrap_or(0.0), lyrics: pick(item)? })).collect();
    let distance = |item: &Candidate| if duration > 0.0 && item.duration > 0.0 { (item.duration - duration).abs() } else { 9999.0 };
    list.sort_by(|a, b| a.lyrics.synced.is_empty().cmp(&b.lyrics.synced.is_empty()).then(distance(a).total_cmp(&distance(b))));
    list.truncate(40);
    Ok(list)
}

/// (milliseconds, words), in order.
pub fn parse(synced: &str) -> Vec<(i64, String)> {
    let mut lines = Vec::new();
    for line in synced.lines() {
        let words = STAMP.replace_all(line, "").trim().to_owned();
        for stamp in STAMP.captures_iter(line) { lines.push(((stamp[1].parse::<f64>().unwrap_or(0.0) * 60_000.0 + stamp[2].parse::<f64>().unwrap_or(0.0) * 1000.0) as i64, words.clone())); }
    }
    lines.sort_by_key(|line| line.0);
    lines
}
fn write(lines: &[(i64, String)]) -> String { lines.iter().map(|(time, words)| format!("[{:02}:{:05.2}]{words}", time.max(&0) / 60_000, (time.max(&0) % 60_000) as f64 / 1000.0)).collect::<Vec<_>>().join("\n") }
pub fn plain_from(synced: &str) -> String { parse(synced).into_iter().map(|line| line.1).collect::<Vec<_>>().join("\n") }
/// Text typed or pasted by the user: with times or without.
pub fn typed(text: &str) -> Lyrics { let text = text.trim(); if STAMP.is_match(text) { Lyrics { plain: plain_from(text), synced: text.to_owned() } } else { Lyrics { plain: text.to_owned(), synced: String::new() } } }
/// For a file played or saved at another speed.
pub fn scaled(synced: &str, rate: f64) -> String { let lines: Vec<_> = parse(synced).into_iter().map(|(time, words)| ((time as f64 / rate.max(0.1)) as i64, words)).collect(); write(&lines) }
/// Lyrics of the whole song, made right for a file cut with these operations ({"startMs", "endMs", "mode": "keep" or "remove"}).
pub fn after_cuts(lyrics: Lyrics, operations: &[Value]) -> Lyrics {
    let mut lines = parse(&lyrics.synced);
    if lines.is_empty() || operations.is_empty() { return lyrics; }
    for operation in operations {
        let (start, end) = (operation["startMs"].as_i64().unwrap_or(0), operation["endMs"].as_i64().unwrap_or(0));
        if operation["mode"] == "keep" {
            let before = lines.iter().rfind(|line| line.0 < start && !line.1.is_empty()).cloned();
            lines.retain(|line| (start..end).contains(&line.0));
            for line in &mut lines { line.0 -= start; }
            // The line being sung when the cut begins stays visible
            if let Some((_, words)) = before && lines.first().is_none_or(|first| first.0 > 400) { lines.insert(0, (0, words)); }
        } else {
            lines.retain(|line| line.0 < start || line.0 >= end);
            for line in &mut lines { if line.0 >= end { line.0 -= end - start; } }
        }
    }
    Lyrics { plain: lines.iter().map(|line| line.1.as_str()).collect::<Vec<_>>().join("\n"), synced: write(&lines) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEXT: &str = "[00:10.00]uno\n[00:20.50][00:40.00]due\n[00:30.00]tre";
    #[test]
    fn times_are_read_cut_and_scaled() {
        assert_eq!(parse(TEXT), [(10_000, "uno".into()), (20_500, "due".into()), (30_000, "tre".into()), (40_000, "due".into())]);
        assert_eq!(parse(&scaled(TEXT, 2.0))[1].0, 10_250);
        let whole = typed(TEXT);
        let kept = after_cuts(whole.clone(), &[json!({"startMs": 15000, "endMs": 35000, "mode": "keep"})]);
        assert_eq!(parse(&kept.synced), [(0, "uno".into()), (5_500, "due".into()), (15_000, "tre".into())]);
        let removed = after_cuts(whole, &[json!({"startMs": 15000, "endMs": 25000, "mode": "remove"})]);
        assert_eq!(parse(&removed.synced).iter().map(|line| line.0).collect::<Vec<_>>(), [10_000, 20_000, 30_000]);
    }
    #[test]
    fn titles_are_cleaned_for_the_search() {
        assert_eq!(default_query("Canzone (Official Video) [HD]", "Tizio, Caio"), "Tizio Canzone");
        assert_eq!(default_query("Canzone - Remastered 2011", "Tizio feat. Caio"), "Tizio Canzone");
        assert_eq!(typed("ciao\nmondo"), Lyrics { plain: "ciao\nmondo".into(), synced: String::new() });
    }
}

//! Lyrics from lrclib.net (with times) or lyrics.ovh (plain), and the edits that keep the times right after a cut or a speed change.
use crate::net;
use anyhow::Result;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const API: &str = "https://lrclib.net/api";
static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(\d+):(\d+(?:\.\d+)?)\]").unwrap());
static NOISE: &str = r"official|officiel|oficial|ufficiale|offizielles|video ?clip|videoclip|clip|video|audio|lyrics?|letra|paroles|testo|visuali[sz]er|remaster(ed)?|remastering|m/v|mv|hd|hq|4k|8k|uhd|1080p|720p|60 ?fps|explicit|color ?coded|sub(titulado|titles|bed)?|karaoke|taglio|prod\.?|full song|free download|out now|premiere|vevo|with lyrics|high quality|upscaled";
static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*[\(\[\{【「〔（［][^\)\]\}】」〕）］]*[\)\]\}】」〕）］]").unwrap());
static NOISY: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?i)\b(?:{NOISE}|feat|ft|featuring|con|with)\b")).unwrap());
/// The same words at the end of the title, without brackets: "Song Official Music Video HD"
static TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?i)(?:[\s\-–—|·:,/]+(?:{NOISE}|music|new|original|the|di|del|and|e|\+|&|w/|with|(?:19|20)\d\d))+\s*$")).unwrap());
static GUEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+(?:feat\.?|ft\.?|featuring)\s.*$").unwrap());
static ENDING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+-\s+((\d{4}\s+)?remaster(ed)?|live|radio edit|single version|album version|from ).*$").unwrap());
static CHANNEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*(?:-\s*topic|vevo|official( channel)?|oficial|ufficiale|tv|music|records?|channel|band)\s*$").unwrap());
static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new("^(.*?)\\s*[\"“”«„](.+?)[\"“”»](.*)$").unwrap());
static OTHERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i),|&| feat\.? | ft\.? | x ").unwrap());

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lyrics { pub plain: String, pub synced: String }
#[derive(Clone, Debug)]
pub struct Candidate { pub title: String, pub artist: String, pub album: String, pub duration: f64, pub lyrics: Lyrics }

fn encoded(text: &str) -> String { text.bytes().map(|byte| if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect() }
pub fn clean_title(title: &str) -> String {
    let title: String = title.chars().filter(|letter| !matches!(*letter as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0xFE0F | 0x200B..=0x200D)).collect();
    let title = title.split(" #").next().unwrap_or("");
    let title = GROUP.replace_all(title, |group: &regex::Captures| if NOISY.is_match(&group[0]) { String::new() } else { group[0].to_owned() });
    let title = GUEST.replace(&ENDING.replace(&title, ""), "").trim().to_owned();
    // A song may really be called "Video" or "Audio"
    let short = TAIL.replace(&title, "").trim().to_owned();
    if short.chars().any(char::is_alphanumeric) { short } else { title }
}
fn clean_channel(name: &str) -> String { let short = CHANNEL.replace(name, ""); let short = short.trim(); if short.is_empty() { name.trim().to_owned() } else { short.to_owned() } }
fn words(text: &str) -> Vec<String> { text.to_lowercase().split(|letter: char| !letter.is_alphanumeric() && letter != '\'' && letter != '’').map(|word| word.replace(['\'', '’'], "")).filter(|word| !word.is_empty()).collect() }
/// How a messy video title can be read, most likely first: (artist, title). Titles come as "Artist - Song (Official Video)", "Song - Artist",
/// "Artist \"Song\" M/V", "Song | Artist | Channel", or with an uploader that has nothing to do with the song.
pub fn guesses(title: &str, artist: &str) -> Vec<(String, String)> {
    let (clean, channel) = (clean_title(title), clean_channel(&main_artist(artist)));
    let mut list: Vec<(String, String)> = Vec::new();
    let mut add = |artist: &str, title: &str| {
        let bare = |text: &str| text.trim().trim_matches(['"', '“', '”', '-', '|', ' ', '·', ',']).trim().to_owned();
        let pair = (bare(&clean_channel(&main_artist(artist))), bare(&clean_title(title)));
        if !pair.1.is_empty() && !list.contains(&pair) && list.len() < 8 { list.push(pair); }
    };
    let parts: Vec<&str> = [" - ", " – ", " — ", " | ", " ~ ", " ・ ", " / ", ": ", " // "].iter().fold(vec![clean.as_str()], |parts, mark| parts.into_iter().flat_map(|part| part.split(mark)).collect()).into_iter().map(str::trim).filter(|part| part.chars().any(char::is_alphanumeric)).collect();
    let known = parts.iter().position(|part| words(part) == words(&channel));
    if parts.len() == 1 { add(&channel, &clean); }
    match known { Some(place) if parts.len() > 1 => add(&channel, parts[if place == 0 { 1 } else { 0 }]), _ => {} }
    if parts.len() > 1 { add(parts[0], parts[1]); add(parts[1], parts[0]); }
    if let Some(found) = QUOTED.captures(&clean) { add(if found[1].trim().is_empty() { &channel } else { &found[1] }, &found[2]); }
    if parts.len() > 2 { add(parts[0], parts[2]); add(parts[1], parts[2]); }
    add(&channel, &GROUP.replace_all(&clean, ""));
    add(&channel, &clean);
    add("", &clean);
    list
}
/// 0 = another song, 1 = everything fits. Words must appear in the title or in the channel, and the length must be near.
fn likeness(found: &Candidate, title: &str, artist: &str, duration: f64) -> f64 {
    let known = words(&format!("{title} {artist}"));
    let joined = known.concat();
    let share = |text: &str| { let wanted = words(text); if wanted.is_empty() { 0.0 } else { wanted.iter().filter(|word| known.contains(word)).count() as f64 / wanted.len() as f64 } };
    let name = share(&GROUP.replace_all(&clean_title(&found.title), ""));
    let singer = words(&main_artist(&found.artist)).concat();
    let singer = if !singer.is_empty() && joined.contains(&singer) { 1.0 } else { share(&found.artist) };
    let gap = if duration > 0.0 && found.duration > 0.0 { (found.duration - duration).abs() } else { 5.0 };
    // How much of the cleaned title the song explains: "Hello" must not win for "Hello Goodbye"
    let explained = { let all = words(&format!("{} {}", found.title, found.artist)); let wanted = words(&clean_title(title)); if wanted.is_empty() { 0.0 } else { wanted.iter().filter(|word| all.contains(word)).count() as f64 / wanted.len() as f64 } };
    if name < 0.75 || (singer < 0.5 && (gap > 3.0 || explained < 0.6)) || gap > 45.0 { return 0.0; }
    name * 0.35 + singer * 0.3 + explained * 0.2 + (1.0 - (gap / 20.0).min(1.0)) * 0.15
}
/// Times made for a recording of another length would be wrong: the words alone are still right.
fn fitting(found: Candidate, duration: f64) -> Lyrics { let far = duration > 0.0 && found.duration > 0.0 && (found.duration - duration).abs() > 12.0; Lyrics { synced: if far { String::new() } else { found.lyrics.synced }, plain: found.lyrics.plain } }
pub fn main_artist(artist: &str) -> String { OTHERS.split(artist).next().unwrap_or("").trim().to_owned() }
pub fn default_query(title: &str, artist: &str) -> String { guesses(title, artist).into_iter().next().map(|(artist, title)| format!("{artist} {title}").trim().to_owned()).unwrap_or_default() }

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
    let guesses = guesses(title, artist);
    let first = lrclib(&guesses, title, artist, album, duration);
    if let Ok(Some(found)) = first { return Ok(Some(found)); }
    for (artist, title) in guesses.iter().filter(|(artist, _)| !artist.is_empty()).take(3) {
        if let Ok(Some(found)) = ask(&format!("https://api.lyrics.ovh/v1/{}/{}", encoded(artist), encoded(title))) {
            let text = found["lyrics"].as_str().unwrap_or("");
            let text = if text.starts_with("Paroles de la chanson") { text.split_once('\n').map_or("", |parts| parts.1) } else { text }.trim();
            if !text.is_empty() { return Ok(Some(Lyrics { plain: text.replace("\r\n", "\n"), synced: String::new() })); }
        }
    }
    first
}
fn lrclib(guesses: &[(String, String)], title: &str, artist: &str, album: &str, duration: f64) -> Result<Option<Lyrics>> {
    // The exact song, when the first reading of the title is already right
    if let Some((artist, title)) = guesses.first().filter(|(artist, _)| !artist.is_empty()) && duration > 0.0 {
        let exact = format!("{API}/get?track_name={}&artist_name={}&duration={}", encoded(title), encoded(artist), duration.round() as i64);
        if !album.is_empty() && let Some(found) = ask(&format!("{exact}&album_name={}", encoded(album)))?.as_ref().and_then(pick) { return Ok(Some(found)); }
        if let Some(found) = ask(&exact)?.as_ref().and_then(pick) { return Ok(Some(found)); }
    }
    let mut best: Option<(f64, Candidate)> = None;
    let mut asked = Vec::new();
    for (singer, name) in guesses {
        let query = format!("{singer} {name}").trim().to_lowercase();
        if asked.contains(&query) { continue; }
        for candidate in search(&query, duration)? {
            let points = likeness(&candidate, title, artist, duration) + if candidate.lyrics.synced.is_empty() { 0.0 } else { 0.04 };
            if points >= 0.6 && best.as_ref().is_none_or(|best| points > best.0) { best = Some((points, candidate)); }
        }
        if best.as_ref().is_some_and(|best| best.0 > 0.9) { break; }
        asked.push(query);
    }
    Ok(best.map(|(_, found)| fitting(found, duration)))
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
    /// Real, messy YouTube titles. Needs SONUS_TEST_HELPER (as the other tests that use the internet).
    #[test]
    fn finds_lyrics_of_messy_titles() {
        if std::env::var_os("SONUS_TEST_HELPER").is_none() { eprintln!("SKIPPED: no SONUS_TEST_HELPER"); return; }
        let list = [
            ("Queen – Bohemian Rhapsody (Official Video Remastered)", "Queen Official", 360.0, "mama"),
            ("a-ha - Take On Me (Official Video) [4K]", "a-ha", 244.0, "take on me"),
            ("Eminem - Lose Yourself [HD]", "msvogue23", 324.0, "palms are sweaty"),
            ("PSY - GANGNAM STYLE(강남스타일) M/V", "officialpsy", 253.0, "강남"),
            ("Måneskin - ZITTI E BUONI (Official Video – Sanremo 2021)", "ManeskinVEVO", 197.0, "buonasera"),
            ("Luis Fonsi - Despacito ft. Daddy Yankee", "LuisFonsiVEVO", 282.0, "despacito"),
            ("Linkin Park - In The End [Official HD Music Video]", "Linkin Park", 219.0, "in the end"),
            ("The Weeknd - Blinding Lights (Lyrics)", "7clouds", 201.0, "blinded"),
            ("LEAVE THE DOOR OPEN | Bruno Mars, Anderson .Paak, Silk Sonic | Official Video HD", "Some Fan Channel", 242.0, "door open"),
            ("BLACKPINK - ‘Kill This Love’ M/V", "BLACKPINK", 194.0, "kill this love"),
            ("Toto Cutugno - L'Italiano (con testo) HQ audio", "musica italiana 80", 240.0, "lasciatemi cantare"),
            ("Darude - Sandstorm", "Ultra Music", 233.0, ""),
        ];
        let results: Vec<_> = std::thread::scope(|scope| list.iter().collect::<Vec<_>>().chunks(3).map(|part| { let part = part.to_vec(); scope.spawn(move || part.into_iter().map(|(title, artist, duration, words)| { let found = fetch(title, artist, "", *duration); (*title, *words, found) }).collect::<Vec<_>>()) }).collect::<Vec<_>>().into_iter().flat_map(|thread| thread.join().unwrap()).collect());
        let mut wrong = 0;
        for (title, words, found) in results {
            let found = found.unwrap();
            let text = found.as_ref().map(|found| found.plain.to_lowercase()).unwrap_or_default();
            let good = text.contains(words);
            eprintln!("{} {title}: {} letters, timed {}, {:?}", if good { "ok   " } else { "WRONG" }, text.len(), found.is_some_and(|found| !found.synced.is_empty()), text.chars().take(50).collect::<String>());
            wrong += !good as i32;
        }
        assert!(wrong <= 1, "{wrong} wrong");
    }
    #[test]
    fn titles_are_cleaned_for_the_search() {
        assert_eq!(default_query("Canzone (Official Video) [HD]", "Tizio, Caio"), "Tizio Canzone");
        assert_eq!(default_query("Canzone - Remastered 2011", "Tizio feat. Caio"), "Tizio Canzone");
        let first = |title: &str, artist: &str| guesses(title, artist)[0].clone();
        let pair = |artist: &str, title: &str| (artist.to_owned(), title.to_owned());
        assert_eq!(first("Tizio - Bella Canzone (Official Music Video) [4K Remastered]", "TizioVEVO"), pair("Tizio", "Bella Canzone"));
        assert_eq!(first("Bella Canzone", "Tizio - Topic"), pair("Tizio", "Bella Canzone"));
        assert_eq!(first("TIZIO | BELLA CANZONE | Official Video HD 2019 🔥 #pop #hit", "Etichetta Records"), pair("TIZIO", "BELLA CANZONE"));
        assert_eq!(first("Bella Canzone - Tizio (Lyrics)", "Tizio"), pair("Tizio", "Bella Canzone"));
        assert!(guesses("Tizio 티지오 'Bella' \"Canzone\" M/V", "LABEL").contains(&pair("Tizio 티지오 'Bella'", "Canzone")));
        assert_eq!(first("Video", "Tizio"), pair("Tizio", "Video"));
        assert_eq!(typed("ciao\nmondo"), Lyrics { plain: "ciao\nmondo".into(), synced: String::new() });
    }
}

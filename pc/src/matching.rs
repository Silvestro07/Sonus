//! Finds the YouTube video of a song known only by name (Spotify imports), and says how sure it is.
use crate::youtube::Found;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted { pub id: String, pub title: String, pub artist: String, pub main_artist: String, pub album: String, pub duration: f64, pub image: Option<String> }
impl Wanted {
    pub fn query(&self) -> String { format!("{} - {}", self.main_artist, self.title).trim_matches([' ', '-']).to_owned() }
}
const OTHER_VERSIONS: &[&str] = &["live", "cover", "karaoke", "remix", "sped up", "speed up", "slowed", "nightcore", "instrumental", "8d", "reverb", "bass boosted", "reaction", "tutorial", "acoustic", "piano version", "extended"];

fn normal(text: &str) -> String {
    static GUESTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(feat[^)]*\)|\[feat[^\]]*\]|feat\..*$|ft\..*$").expect("regex"));
    let text = text.to_lowercase();
    let clean: String = GUESTS.replace_all(&text, " ").chars().map(|letter| if letter.is_alphanumeric() { letter } else { ' ' }).collect();
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn contains_words(text: &str, words: &str) -> bool { format!(" {text} ").contains(&format!(" {words} ")) }

/// Same points as 1.x: 30 title, 15 artist, bonuses for official audio, penalties for other versions and lengths.
pub fn score(found: &Found, wanted: &Wanted) -> f64 {
    let (title, channel) = (normal(&found.title), found.channel.to_lowercase());
    let (wanted_title, wanted_artist) = (normal(&wanted.title), normal(&wanted.main_artist));
    let mut points = 0.0;
    let mut words: Vec<&str> = wanted_title.split(' ').filter(|word| word.chars().count() > 1).collect();
    if words.is_empty() { words = wanted_title.split_whitespace().collect(); }
    if !words.is_empty() { points += 30.0 * words.iter().filter(|word| title.contains(**word)).count() as f64 / words.len() as f64; }
    if !wanted_artist.is_empty() && wanted_artist.split(' ').all(|word| title.contains(word) || channel.contains(word)) { points += 15.0; }
    if channel.contains("topic") { points += 8.0; }
    if ["official audio", "audio ufficiale"].iter().any(|text| title.contains(text)) { points += 5.0; }
    if ["official video", "video ufficiale"].iter().any(|text| title.contains(text)) { points += 2.0; }
    let original = normal(&format!("{} {}", wanted.title, wanted.album));
    for word in OTHER_VERSIONS { if contains_words(&title, word) && !contains_words(&original, word) { points -= 18.0; } }
    if wanted.duration > 0.0 && found.duration > 0.0 {
        let difference = (found.duration - wanted.duration).abs();
        if difference > 3.0 { points -= (difference * 0.6).min(40.0); }
        if difference > 60.0 { points -= 30.0; }
    }
    points
}
/// Below this the import asks the user to check the song.
pub const SURE: f64 = 38.0;

pub fn ranked(found: Vec<Found>, wanted: &Wanted) -> Vec<(f64, Found)> {
    let mut list: Vec<_> = found.into_iter().map(|found| (score(&found, wanted), found)).collect();
    list.sort_by(|a, b| b.0.total_cmp(&a.0));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_real_song() {
        let wanted = Wanted { title: "Night Drive (feat. Guest)".into(), main_artist: "Some Band".into(), duration: 200.0, ..Default::default() };
        let video = |title: &str, channel: &str, duration| Found { title: title.into(), channel: channel.into(), duration, ..Default::default() };
        let list = ranked(vec![video("Some Band - Night Drive (Live)", "Some Band", 260.0), video("Night Drive", "Some Band - Topic", 201.0),
            video("Night Drive slowed + reverb", "someone", 240.0), video("Other song", "Some Band - Topic", 200.0)], &wanted);
        assert_eq!(list[0].1.title, "Night Drive");
        assert!(list[0].0 >= SURE && list[1].0 < SURE, "{list:?}");
        // "alive" is not a live version, and a remix is fine when a remix is wanted
        assert!(score(&video("Some Band - Alive", "Some Band", 0.0), &Wanted { title: "Alive".into(), main_artist: "Some Band".into(), ..Default::default() }) >= SURE);
        assert!(score(&video("Some Band - Go (Remix)", "Some Band", 0.0), &Wanted { title: "Go - Remix".into(), main_artist: "Some Band".into(), ..Default::default() }) >= SURE);
    }
}

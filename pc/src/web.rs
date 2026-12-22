//! Songs that are not in the library yet: from YouTube, Spotify links and Deezer's public charts, plus the "Scopri" page made from them.
use crate::{config, db::Song, files::split_artist_title, matching::Wanted, net, youtube::{Found, YouTube}};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::{HashMap, HashSet}, path::Path};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Track { pub title: String, pub artist: String, pub main_artist: String, pub album: String, pub duration: f64, pub image: Option<String>, pub url: Option<String>, pub spotify: Option<String>, pub views: Option<i64> }
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Artist { pub id: i64, pub name: String, pub image: String }
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Album { pub id: i64, pub title: String, pub artist: String, pub image: String, pub date: String }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Items { Tracks(Vec<Track>), Artists(Vec<Artist>), Albums(Vec<Album>) }
/// `title` is Italian and gets translated; "{}" in it is `name`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section { pub title: String, pub name: String, pub items: Items }
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Discover { pub built_at: f64, pub sections: Vec<Section> }
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Playlist { pub kind: String, pub name: String, pub detail: String, pub image: Option<String>, pub tracks: Vec<SpotifyTrack> }
#[derive(Clone, Debug, Default, Deserialize)]
pub struct SpotifyTrack { pub id: String, pub title: String, pub artist: String, pub main_artist: String, pub album: String, pub duration: f64, pub image: Option<String> }

pub fn normal(text: &str) -> String { text.to_lowercase().split(|letter: char| !letter.is_alphanumeric()).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ") }
/// Two names for the same song give the same key.
pub fn key(title: &str, artist: &str) -> String { format!("{}|{}", normal(title.split(['(', '[']).next().unwrap_or(title)), normal(&crate::lyrics::main_artist(artist))) }
pub fn is_spotify(text: &str) -> bool { let text = text.trim().to_lowercase(); text.contains("open.spotify.com/") || text.contains("play.spotify.com/") || text.starts_with("spotify:") }
pub fn is_link(text: &str) -> bool { let text = text.trim().to_lowercase(); text.starts_with("http://") || text.starts_with("https://") }
/// Most watched first; videos without a number stay last, in YouTube's order.
pub fn by_views(tracks: &mut [Track]) { tracks.sort_by_key(|track| std::cmp::Reverse(track.views.unwrap_or(-1))); }
/// The video's number inside a YouTube link.
pub fn video_id(url: &str) -> Option<&str> {
    let start = ["watch?v=", "youtu.be/", "&v=", "/shorts/", "/embed/"].iter().find_map(|mark| url.find(mark).map(|place| place + mark.len()))?;
    let id = url.get(start..start + 11)?;
    id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)).then_some(id)
}

impl Track {
    pub fn from_youtube(found: &Found) -> Self {
        let (artist, title) = split_artist_title(&found.title, &found.channel);
        let image = video_id(&found.url).map(|id| format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"));
        Self { title, main_artist: crate::lyrics::main_artist(&artist), artist, duration: found.duration, image, url: Some(found.url.clone()), views: found.views, ..Default::default() }
    }
    fn from_deezer(item: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
        let artist = text(&item["artist"]["name"]);
        Self { title: text(if item["title_short"].is_string() { &item["title_short"] } else { &item["title"] }), main_artist: artist.clone(), artist, album: text(&item["album"]["title"]), duration: item["duration"].as_f64().unwrap_or(0.0), image: picture(&item["album"], "cover"), ..Default::default() }
    }
    /// What the player opens: the video itself, or a search that happens when the song is played.
    pub fn target(&self) -> String { match &self.url { Some(url) if !url.is_empty() => url.clone(), _ => format!("ytsearch1:{} audio", self.wanted().query()) } }
    pub fn wanted(&self) -> Wanted { Wanted { id: self.spotify.clone().unwrap_or_default(), title: self.title.clone(), artist: self.artist.clone(), main_artist: if self.main_artist.is_empty() { crate::lyrics::main_artist(&self.artist) } else { self.main_artist.clone() }, album: self.album.clone(), duration: self.duration, image: self.image.clone() } }
    pub fn found(&self) -> Found { Found { id: self.url.as_deref().and_then(video_id).unwrap_or("").into(), title: self.title.clone(), channel: self.artist.clone(), duration: self.duration, url: self.url.clone().unwrap_or_default(), ..Default::default() } }
    pub fn key(&self) -> String { key(&self.title, &self.artist) }
}
impl From<SpotifyTrack> for Track { fn from(track: SpotifyTrack) -> Self { Self { title: track.title, artist: track.artist, main_artist: track.main_artist, album: track.album, duration: track.duration, image: track.image, url: None, spotify: Some(track.id), views: None } } }

fn picture(item: &Value, name: &str) -> Option<String> { [format!("{name}_big"), format!("{name}_medium"), format!("{name}_xl")].iter().find_map(|key| item[key.as_str()].as_str()).filter(|url| !url.is_empty()).map(str::to_owned) }
fn deezer(path: &str) -> Result<Vec<Value>> {
    let mut answer = net::get_json(&format!("https://api.deezer.com{path}"))?;
    anyhow::ensure!(answer.get("error").is_none(), "Deezer: {}", answer["error"]["message"].as_str().unwrap_or("errore"));
    Ok(answer["data"].as_array_mut().map(std::mem::take).unwrap_or_default())
}
fn encoded(text: &str) -> String { text.bytes().map(|byte| if byte.is_ascii_alphanumeric() { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect() }
fn artist_of(item: &Value) -> Artist { Artist { id: item["id"].as_i64().unwrap_or(0), name: item["name"].as_str().unwrap_or("").into(), image: picture(item, "picture").unwrap_or_default() } }
fn album_of(item: &Value, artist: &str) -> Album { Album { id: item["id"].as_i64().unwrap_or(0), title: item["title"].as_str().unwrap_or("").into(), artist: artist.into(), image: picture(item, "cover").unwrap_or_default(), date: item["release_date"].as_str().unwrap_or("").into() } }

pub fn find_artist(name: &str) -> Result<Option<Artist>> { Ok(deezer(&format!("/search/artist?q={}&limit=1", encoded(name)))?.first().map(artist_of)) }
pub fn top_tracks(artist: i64, limit: usize) -> Result<Vec<Track>> { Ok(deezer(&format!("/artist/{artist}/top?limit={limit}"))?.iter().map(Track::from_deezer).collect()) }
pub fn similar(artist: i64, limit: usize) -> Result<Vec<Artist>> { Ok(deezer(&format!("/artist/{artist}/related?limit={limit}"))?.iter().map(artist_of).collect()) }
pub fn albums(artist: &Artist) -> Result<Vec<Album>> { Ok(deezer(&format!("/artist/{}/albums?limit=40", artist.id))?.iter().map(|item| album_of(item, &artist.name)).collect()) }
pub fn album_tracks(album: &Album) -> Result<Vec<Track>> {
    Ok(deezer(&format!("/album/{}/tracks?limit=100", album.id))?.iter().map(|item| Track { album: album.title.clone(), image: Some(album.image.clone()), ..Track::from_deezer(item) }).collect())
}
pub fn chart(limit: usize) -> Result<Vec<Track>> { Ok(deezer(&format!("/chart/0/tracks?limit={limit}"))?.iter().map(Track::from_deezer).collect()) }
pub fn top_italy(limit: usize) -> Result<Vec<Track>> {
    let lists = deezer("/search/playlist?q=Top%20Italia&limit=10")?;
    let chosen = lists.iter().find(|item| item["user"]["name"].as_str().unwrap_or("").to_lowercase().contains("deezer")).or(lists.first()).context("Top Italia")?;
    Ok(deezer(&format!("/playlist/{}/tracks?limit={limit}", chosen["id"]))?.iter().map(Track::from_deezer).collect())
}
/// Songs that YouTube considers similar.
pub fn mix(youtube: &YouTube, id: &str, limit: usize) -> Result<Vec<Track>> {
    Ok(youtube.search(&format!("https://www.youtube.com/watch?v={id}&list=RD{id}"), limit as i64 + 1)?.entries.iter().filter(|found| found.id != id).map(Track::from_youtube).collect())
}

/// What the user listens to: favourite artists, the last YouTube songs, what is already in the library.
pub struct Profile { pub artists: Vec<String>, pub recent: Vec<(String, String)>, pub owned: HashSet<String> }
pub fn profile(songs: &[Song]) -> Profile {
    let mut plays: HashMap<String, i64> = HashMap::new();
    let any = songs.iter().any(|song| song.play_count > 0);
    for song in songs { let name = crate::lyrics::main_artist(&song.artist); if !name.is_empty() && (if any { song.play_count > 0 } else { !song.hidden }) { *plays.entry(name).or_default() += song.play_count.max(1); } }
    let mut artists: Vec<(String, i64)> = plays.into_iter().collect();
    artists.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut last: Vec<&Song> = songs.iter().filter(|song| song.last_played.is_some() && song.url.as_deref().and_then(video_id).is_some()).collect();
    last.sort_by(|a, b| b.last_played.partial_cmp(&a.last_played).unwrap_or(std::cmp::Ordering::Equal));
    let (mut seen, mut recent) = (HashSet::new(), Vec::new());
    for song in last { if recent.len() < 2 && seen.insert(crate::lyrics::main_artist(&song.artist)) { recent.push((song.title.clone(), video_id(song.url.as_deref().unwrap_or("")).unwrap_or("").to_owned())); } }
    Profile { artists: artists.into_iter().take(5).map(|entry| entry.0).collect(), recent, owned: songs.iter().filter(|song| !song.hidden).map(|song| key(&song.title, &song.artist)).collect() }
}
/// Every source is optional: one that does not answer only leaves its section out.
pub fn discover(profile: &Profile, youtube: &YouTube) -> Discover {
    let fresh_from = (crate::db::now() - 90.0 * 86400.0) as i64;
    let known: HashSet<String> = profile.artists.iter().map(|name| normal(name)).collect();
    let (mut yours, mut others, mut releases) = (Vec::new(), Vec::<Artist>::new(), Vec::new());
    let mut mixes = Vec::new();
    let (mut world, mut italy) = (Vec::new(), Vec::new());
    std::thread::scope(|scope| {
        let artists: Vec<_> = profile.artists.iter().map(|name| scope.spawn(move || { let artist = find_artist(name).ok().flatten()?; Some((similar(artist.id, 6).unwrap_or_default(), albums(&artist).unwrap_or_default(), artist)) })).collect();
        let radios: Vec<_> = profile.recent.iter().map(|(title, id)| (title, scope.spawn(move || mix(youtube, id, 20).unwrap_or_default()))).collect();
        let (all, italian) = (scope.spawn(|| chart(25).unwrap_or_default()), scope.spawn(|| top_italy(25).unwrap_or_default()));
        for found in artists.into_iter().filter_map(|thread| thread.join().ok().flatten()) {
            for artist in found.0 { if !known.contains(&normal(&artist.name)) && others.iter().all(|other| other.id != artist.id) { others.push(artist); } }
            releases.extend(found.1.into_iter().filter(|album| days(&album.date).is_some_and(|day| day * 86400 >= fresh_from)));
            yours.push(found.2);
        }
        mixes = radios.into_iter().map(|(title, thread)| (title.clone(), thread.join().unwrap_or_default())).collect();
        (world, italy) = (all.join().unwrap_or_default(), italian.join().unwrap_or_default());
    });
    let mut seen = HashSet::new();
    let mut new = |tracks: Vec<Track>| tracks.into_iter().filter(|track| { let key = track.key(); !profile.owned.contains(&key) && seen.insert(key) }).collect::<Vec<_>>();
    let tops: Vec<Vec<Track>> = std::thread::scope(|scope| others.iter().take(8).map(|artist| scope.spawn(|| top_tracks(artist.id, 3).unwrap_or_default())).collect::<Vec<_>>().into_iter().map(|thread| thread.join().unwrap_or_default()).collect());
    // One song of each artist in turn, so that the first ones are not all by the same
    let mixed: Vec<Track> = (0..3).flat_map(|place| tops.iter().filter_map(move |list| list.get(place).cloned())).collect();
    let mut sections = Vec::new();
    let mut add = |title: &str, name: &str, items: Items| if match &items { Items::Tracks(list) => !list.is_empty(), Items::Artists(list) => !list.is_empty(), Items::Albums(list) => !list.is_empty() } { sections.push(Section { title: title.into(), name: name.into(), items }); };
    add("Consigliate per te", "", Items::Tracks(new(mixed)));
    for (title, tracks) in mixes { add("Perché hai ascoltato \"{}\"", &title, Items::Tracks(new(tracks))); }
    releases.sort_by(|a, b| b.date.cmp(&a.date));
    releases.truncate(16);
    add("Novità per te", "", Items::Albums(releases));
    others.truncate(16);
    add("Artisti che potrebbero piacerti", "", Items::Artists(others));
    add("I tuoi artisti", "", Items::Artists(yours));
    add("Classifica mondiale", "", Items::Tracks(world));
    add("Top Italia", "", Items::Tracks(italy));
    Discover { built_at: crate::db::now(), sections }
}
/// Days since 1970 of a "2026-12-22" date.
fn days(date: &str) -> Option<i64> {
    let mut parts = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let (year, month) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    Some(year * 365 + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + (month * 153 + 2) / 5 + day - 1 - 719_468)
}
pub fn load(path: &Path) -> Option<Discover> { serde_json::from_slice::<Discover>(&std::fs::read(path).ok()?).ok().filter(|found| crate::db::now() - found.built_at < 6.0 * 3600.0) }
pub fn save(path: &Path, found: &Discover) -> Result<()> { config::write_whole(path, &serde_json::to_vec(found)?) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn most_watched_come_first() {
        let mut list: Vec<Track> = [Some(5), None, Some(90), Some(5), None].into_iter().enumerate().map(|(index, views)| Track { title: index.to_string(), views, ..Default::default() }).collect();
        by_views(&mut list);
        assert_eq!(list.iter().map(|track| track.title.as_str()).collect::<String>(), "20314");
    }
    #[test]
    fn links_keys_and_dates() {
        assert_eq!(video_id("https://youtu.be/fJ9rUzIMcZQ?t=3"), Some("fJ9rUzIMcZQ"));
        assert_eq!(video_id("https://www.youtube.com/watch?list=x&v=fJ9rUzIMcZQ"), Some("fJ9rUzIMcZQ"));
        assert_eq!(video_id("https://example.com/"), None);
        assert!(is_spotify("https://open.spotify.com/playlist/x") && !is_spotify("spot"));
        assert_eq!(key("La Canzone (feat. X)", "Tizio & Caio"), key("la canzone", "TIZIO"));
        assert_eq!((days("1970-01-01"), days("2000-03-01"), days("2026-12-22"), days("0000")), (Some(0), Some(11017), Some(20809), None));
        assert_eq!(Track { title: "Uno".into(), artist: "Tizio, Caio".into(), ..Default::default() }.target(), "ytsearch1:Tizio - Uno audio");
    }
}

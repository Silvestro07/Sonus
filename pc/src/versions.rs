//! A playlist of the library as a version that can be joined with the versions of others (shared playlists, accounts).
use crate::{db::{Database, NewSong}, room::{Track, now_ms, shared::{self, Look}}};
use anyhow::Result;
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde_json::Value;
use std::path::Path;

fn small_cover(path: &str) -> String {
    let Some(picture) = image::ImageReader::open(path).ok().and_then(|reader| reader.with_guessed_format().ok()?.decode().ok()) else { return String::new() };
    let mut data = Vec::new();
    let done = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 80).encode_image(&picture.resize_to_fill(200, 200, image::imageops::FilterType::Triangle).to_rgb8());
    if done.is_ok() { BASE64_STANDARD.encode(data) } else { String::new() }
}
/// The same song in the library, or a new one that is streamed.
pub fn song_for(db: &Database, track: &Track) -> Result<i64> {
    let mut found = match &track.url { Some(url) => db.song_by_url(url)?, None => None };
    if found.is_none() && !track.title.is_empty() { found = db.find_song(&track.title, &track.artist)?; }
    if let Some(song) = found { if song.hidden { db.unhide(&[song.id])?; } return Ok(song.id); }
    let target = track.target();
    db.add_song(&NewSong { path: &format!("stream:{target}"), title: &track.title, artist: &track.artist, album: &track.album, duration: track.duration, cover: None, source: "stream", url: target.starts_with("http").then_some(&target), hidden: false })
}
pub fn of(db: &Database, id: i64, stored: Option<&Value>) -> Option<Value> {
    let playlist = db.playlists().ok()?.into_iter().find(|playlist| playlist.id == id)?;
    let entries = db.entries(id).ok()?;
    let tracks: Vec<Track> = entries.iter().map(|entry| Track::of(&entry.song)).collect();
    let keys = shared::assign_keys(&tracks.iter().map(|track| track.key.clone()).collect::<Vec<_>>(), &entries.iter().map(|entry| entry.share_key.clone().filter(|key| !key.is_empty())).collect::<Vec<_>>());
    for (entry, key) in entries.iter().zip(&keys) { if entry.share_key.as_ref() != Some(key) { db.set_share_key(entry.id, key).ok()?; } }
    let path = playlist.cover.unwrap_or_default();
    let cover = match stored { Some(stored) if stored["_coverSource"] == path.as_str() => stored["cover"].as_str().unwrap_or_default().to_owned(), _ if path.is_empty() => String::new(), _ => small_cover(&path) };
    let mut new = shared::build(&Look { name: playlist.name, description: playlist.description, cover }, &keys.into_iter().zip(tracks).collect::<Vec<_>>(), stored, now_ms());
    new["_coverSource"] = path.into();
    Some(new)
}
pub fn apply(db: &mut Database, covers: &Path, id: i64, new: &Value, old_cover: &str) -> Result<()> {
    let entries = db.entries(id)?;
    let mut known: std::collections::HashMap<&str, i64> = Default::default();
    let mut gone = Vec::new();
    for entry in &entries { match entry.share_key.as_deref().filter(|key| new["tracks"].get(*key).is_some() && !known.contains_key(key)) { Some(key) => { known.insert(key, entry.id); } None => gone.push(entry.id) } }
    db.remove_entries(&gone)?;
    let mut order = Vec::new();
    for key in new["order"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Some(entry) = known.get(key) { order.push(*entry); continue; }
        let Ok(track) = serde_json::from_value::<Track>(new["tracks"][key].clone()) else { continue };
        let song = song_for(db, &track)?;
        order.push(db.add_entry(id, song, key)?);
    }
    db.order_entries(&order)?;
    let Some(playlist) = db.playlists()?.into_iter().find(|playlist| playlist.id == id) else { return Ok(()) };
    let new_cover = new["cover"].as_str().unwrap_or_default();
    let cover = if new_cover == old_cover { playlist.cover } else if new_cover.is_empty() { None } else { BASE64_STANDARD.decode(new_cover).ok().and_then(|data| crate::files::save_cover(covers, &data).ok()).map(|path: std::path::PathBuf| path.to_string_lossy().into_owned()).filter(|path| Path::new(path).exists()) };
    db.edit_playlist(id, new["name"].as_str().filter(|name| !name.is_empty()).unwrap_or(&playlist.name), new["description"].as_str().unwrap_or_default(), cover.as_deref())
}

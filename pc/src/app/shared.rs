//! Playlists shared with a code: every copy gets what the others add, remove, move and rename.
use super::{App, on_ui, text::{tr, trf}};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde_json::{Value, json};
use slint::Timer;
use sonus::{db::NewSong, link::{self, Kind, Link, News}, room::{Track, now_ms, shared::{self, Look}}};
use std::{cell::{Cell, RefCell}, path::Path, rc::Rc, sync::Arc, time::{Duration, Instant}};

/// The server counts minutes of connection: it is used for a while after a change, then for a look every five minutes.
const AWAKE: Duration = Duration::from_secs(180);
const LOOK: Duration = Duration::from_secs(45);
#[derive(Default)]
pub struct State { link: RefCell<Option<Arc<Link>>>, sleep_at: Cell<Option<Instant>>, look_at: Cell<Option<Instant>>, changes: Cell<u64>, looked: Cell<Option<Instant>> }

fn small_cover(path: &str) -> String {
    let Some(picture) = image::ImageReader::open(path).ok().and_then(|reader| reader.with_guessed_format().ok()?.decode().ok()) else { return String::new() };
    let mut data = Vec::new();
    let done = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 80).encode_image(&picture.resize_to_fill(200, 200, image::imageops::FilterType::Triangle).to_rgb8());
    if done.is_ok() { BASE64_STANDARD.encode(data) } else { String::new() }
}
impl App {
    fn shared_link(&self) -> Arc<Link> { self.shared.link.borrow_mut().get_or_insert_with(|| Link::new(false, |news| if let News::Message { code, topic, content: Some(content) } = news && topic == "snapshot" && content["tracks"].is_object() { on_ui(move |app| app.shared_arrived(&code, &content)); })).clone() }
    pub(super) fn start_shared(self: &Rc<Self>) {
        let playlists = self.db.borrow().shared_playlists().unwrap_or_default();
        for (_, code, _) in &playlists { self.shared_link().watch(code, "snapshot"); }
        if !playlists.is_empty() { self.wake_shared(AWAKE); }
        self.shared.look_at.set(Some(Instant::now() + Duration::from_secs(300)));
    }
    fn wake_shared(&self, long: Duration) { self.shared_link().start(); let until = Instant::now() + long; if self.shared.sleep_at.get().is_none_or(|sleep| sleep < until) { self.shared.sleep_at.set(Some(until)); } }
    /// Notices every change of the library, wherever it came from.
    pub(super) fn shared_tick(self: &Rc<Self>) {
        let (state, now) = (&self.shared, Instant::now());
        let Some(look) = state.look_at.get() else { return };
        if state.sleep_at.get().is_some_and(|sleep| now > sleep) { let link = self.shared_link(); if link.unsent() { state.sleep_at.set(Some(now + LOOK)); } else { link.stop(); state.sleep_at.set(None); } }
        let any = !self.db.borrow().shared_playlists().unwrap_or_default().is_empty();
        if now > look { state.look_at.set(Some(now + Duration::from_secs(300))); if any { self.wake_shared(LOOK); } }
        if state.looked.get().is_some_and(|looked| now - looked < Duration::from_millis(1500)) { return; }
        state.looked.set(Some(now));
        let changes = self.db.borrow().changes();
        if state.changes.replace(changes) != changes && any { self.publish_shared(); state.changes.set(self.db.borrow().changes()); }
    }
    pub fn publish_shared(self: &Rc<Self>) { for (id, code, stored) in self.db.borrow().shared_playlists().unwrap_or_default() { self.publish_playlist(id, &code, stored, false); } }
    fn publish_playlist(self: &Rc<Self>, id: i64, code: &str, stored: Option<Value>, force: bool) {
        if stored.as_ref().is_some_and(|stored| stored["_awaiting"] == true) { return; }
        let Some(new) = self.local_version(id, stored.as_ref()) else { return };
        if !force && stored.as_ref().is_some_and(|stored| shared::same(stored, &new)) { return; }
        let done = self.db.borrow().set_shared(id, code, &new);
        self.checked(done);
        self.shared_link().publish(code, "snapshot", &shared::public(&new), true);
        self.wake_shared(AWAKE);
    }
    fn local_version(&self, id: i64, stored: Option<&Value>) -> Option<Value> {
        let db = self.db.borrow();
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
    pub fn share_playlist(self: &Rc<Self>, id: i64) {
        let known = self.db.borrow().shared_playlists().unwrap_or_default().into_iter().find(|shared| shared.0 == id);
        let code = known.map_or_else(|| { let code = link::make_code(Kind::Playlist); self.shared_link().watch(&code, "snapshot"); self.publish_playlist(id, &code, None, true); self.refresh_playlists(); code }, |shared| shared.1);
        let done = sonus::desktop::copy_text(&link::link_for(&code)).map_err(anyhow::Error::from);
        self.checked(done);
        self.confirm(&tr("Playlist condivisa"), &format!("{}\n\n{}", trf("Codice: {}", &[&code]), tr("Il link è già copiato: mandalo ai tuoi amici. Chi lo apre, o incolla il codice in Stanze, riceve la playlist. Le modifiche di tutti si sincronizzano da sole.")), &tr("Ho capito"), false, |_| {});
    }
    pub fn stop_sharing(self: &Rc<Self>, id: i64) {
        self.confirm(&tr("Smettere di condividere?"), &tr("La playlist resta com'è, ma le modifiche degli altri non arriveranno più."), &tr("Smetti"), true, move |app| {
            if let Some((_, code, _)) = app.db.borrow().shared_playlists().unwrap_or_default().into_iter().find(|shared| shared.0 == id) { app.shared_link().unwatch(&code); }
            let done = app.db.borrow().unshare(id);
            app.checked(done);
            app.refresh_playlists();
            app.refresh_page(false);
        });
    }
    pub fn add_shared(self: &Rc<Self>, code: &str) {
        if self.db.borrow().shared_playlists().unwrap_or_default().iter().any(|shared| shared.1 == code) { return self.toast_tr("Hai già questa playlist condivisa"); }
        let made = self.db.borrow().create_playlist(&tr("Playlist condivisa"), &tr("Caricamento..."), None);
        let Some(id) = self.checked(made) else { return };
        let done = self.db.borrow().set_shared(id, code, &json!({ "_awaiting": true }));
        self.checked(done);
        self.shared_link().watch(code, "snapshot");
        self.wake_shared(AWAKE);
        self.refresh_playlists();
        self.toast_tr("Cerco la playlist condivisa...");
        let (app, code) = (Rc::downgrade(self), code.to_owned());
        Timer::single_shot(Duration::from_secs(15), move || if let Some(app) = app.upgrade() && app.db.borrow().shared_playlists().unwrap_or_default().iter().any(|shared| shared.1 == code && shared.2.as_ref().is_some_and(|stored| stored["_awaiting"] == true)) { app.toast_tr("Playlist non ancora trovata: arriverà appena il tuo amico apre Sonus (controlla il codice)"); });
    }
    fn shared_arrived(self: &Rc<Self>, code: &str, content: &Value) {
        let Some((id, _, stored)) = self.db.borrow().shared_playlists().unwrap_or_default().into_iter().find(|shared| shared.1 == code) else { return };
        let first = stored.as_ref().is_some_and(|stored| stored["_awaiting"] == true);
        let mine = if first || stored.is_none() { None } else { self.local_version(id, stored.as_ref()) };
        let mut merged = mine.as_ref().map_or_else(|| shared::public(content), |mine| shared::merge(mine, content));
        let old_cover = mine.as_ref().or(stored.as_ref()).and_then(|old| old["cover"].as_str()).unwrap_or_default().to_owned();
        let applied = self.apply_shared(id, &merged, &old_cover);
        if self.checked(applied).is_none() { return; }
        if !shared::same(&merged, content) { self.shared_link().publish(code, "snapshot", &shared::public(&merged), true); }
        merged["_coverSource"] = self.db.borrow().playlists().unwrap_or_default().into_iter().find(|playlist| playlist.id == id).and_then(|playlist| playlist.cover).unwrap_or_default().into();
        let done = self.db.borrow().set_shared(id, code, &merged);
        self.checked(done);
        self.shared.changes.set(self.db.borrow().changes());
        if first { self.toast(&trf("Playlist condivisa \"{}\" aggiunta", &[merged["name"].as_str().unwrap_or_default()])); }
        self.refresh_playlists();
        if self.page() == "playlist" && self.list.playlist.get() == id { self.refresh_page(false); }
    }
    fn apply_shared(&self, id: i64, new: &Value, old_cover: &str) -> anyhow::Result<()> {
        let mut db = self.db.borrow_mut();
        let entries = db.entries(id)?;
        let mut known: std::collections::HashMap<&str, i64> = Default::default();
        let mut gone = Vec::new();
        for entry in &entries { match entry.share_key.as_deref().filter(|key| new["tracks"].get(*key).is_some() && !known.contains_key(key)) { Some(key) => { known.insert(key, entry.id); } None => gone.push(entry.id) } }
        db.remove_entries(&gone)?;
        let mut order = Vec::new();
        for key in new["order"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if let Some(entry) = known.get(key) { order.push(*entry); continue; }
            let Ok(track) = serde_json::from_value::<Track>(new["tracks"][key].clone()) else { continue };
            let found = match track.url.as_deref().map(|url| db.song_by_url(url)).transpose()?.flatten() { Some(song) => Some(song), None if !track.title.is_empty() => db.find_song(&track.title, &track.artist)?, None => None };
            let song = match found { Some(song) => { if song.hidden { db.unhide(&[song.id])?; } song.id } None => { let target = track.target(); db.add_song(&NewSong { path: &format!("stream:{target}"), title: &track.title, artist: &track.artist, album: &track.album, duration: track.duration, cover: None, source: "stream", url: target.starts_with("http").then_some(&target), hidden: false })? } };
            order.push(db.add_entry(id, song, key)?);
        }
        db.order_entries(&order)?;
        let Some(playlist) = db.playlists()?.into_iter().find(|playlist| playlist.id == id) else { return Ok(()) };
        let new_cover = new["cover"].as_str().unwrap_or_default();
        let cover = if new_cover == old_cover { playlist.cover } else if new_cover.is_empty() { None } else { BASE64_STANDARD.decode(new_cover).ok().and_then(|data| sonus::files::save_cover(&self.paths.covers(), &data).ok()).map(|path: std::path::PathBuf| path.to_string_lossy().into_owned()).filter(|path| Path::new(path).exists()) };
        db.edit_playlist(id, new["name"].as_str().filter(|name| !name.is_empty()).unwrap_or(&playlist.name), new["description"].as_str().unwrap_or_default(), cover.as_deref())
    }
    pub(super) fn stop_shared(&self) -> bool { self.shared.link.borrow().as_ref().is_some_and(|link| { let was = link.connected(); link.stop(); was }) }
}

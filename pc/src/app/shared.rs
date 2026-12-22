//! Playlists shared with a code: every copy gets what the others add, remove, move and rename.
use super::{App, on_ui, text::{tr, trf}};
use serde_json::{Value, json};
use slint::Timer;
use sonus::{link::{self, Kind, Link, News}, room::shared, versions};
use std::{cell::{Cell, RefCell}, rc::Rc, sync::Arc, time::{Duration, Instant}};

/// The server counts minutes of connection: it is used for a while after a change, then for a look every five minutes.
const AWAKE: Duration = Duration::from_secs(180);
const LOOK: Duration = Duration::from_secs(45);
#[derive(Default)]
pub struct State { link: RefCell<Option<Arc<Link>>>, sleep_at: Cell<Option<Instant>>, look_at: Cell<Option<Instant>>, changes: Cell<i64>, looked: Cell<Option<Instant>> }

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
        let Some(new) = versions::of(&self.db.borrow(), id, stored.as_ref()) else { return };
        if !force && stored.as_ref().is_some_and(|stored| shared::same(stored, &new)) { return; }
        let done = self.db.borrow().set_shared(id, code, &new);
        self.checked(done);
        self.shared_link().publish(code, "snapshot", &shared::public(&new), true);
        self.wake_shared(AWAKE);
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
        let mine = if first || stored.is_none() { None } else { versions::of(&self.db.borrow(), id, stored.as_ref()) };
        let mut merged = mine.as_ref().map_or_else(|| shared::public(content), |mine| shared::merge(mine, content));
        let old_cover = mine.as_ref().or(stored.as_ref()).and_then(|old| old["cover"].as_str()).unwrap_or_default().to_owned();
        let applied = versions::apply(&mut self.db.borrow_mut(), &self.paths.covers(), id, &merged, &old_cover);
        if self.checked(applied).is_none() { return; }
        if !shared::same(&merged, content) { self.shared_link().publish(code, "snapshot", &shared::public(&merged), true); }
        merged["_coverSource"] = self.db.borrow().playlists().unwrap_or_default().into_iter().find(|playlist| playlist.id == id).and_then(|playlist| playlist.cover).unwrap_or_default().into();
        let done = self.db.borrow().set_shared(id, code, &merged);
        self.checked(done);
        self.shared.changes.set(self.db.borrow().changes());
        self.fill_covers();
        if first { self.toast(&trf("Playlist condivisa \"{}\" aggiunta", &[merged["name"].as_str().unwrap_or_default()])); }
        self.refresh_playlists();
        if self.page() == "playlist" && self.list.playlist.get() == id { self.refresh_page(false); }
    }
    /// Songs that arrived from others or from another PC get their cover, one at a time.
    pub fn fill_covers(self: &Rc<Self>) {
        if self.filling.replace(true) { return; }
        let wanted: Vec<(i64, String)> = self.db.borrow().all_songs().unwrap_or_default().into_iter().filter(|song| song.cover.is_none()).filter_map(|song| Some((song.id, sonus::web::video_id(song.url.as_deref()?)?.to_owned()))).take(400).collect();
        let covers = self.paths.covers();
        self.background(move || for (id, video) in wanted { if let Some(cover) = sonus::downloads::video_cover(&covers, &video) { on_ui(move |app| { let done = app.db.borrow().set_cover(id, &cover.to_string_lossy()); app.checked(done); app.reload_song(id); }); } }, |app, ()| { app.filling.set(false); app.refresh_playlists(); });
    }
    pub(super) fn stop_shared(&self) -> bool { self.shared.link.borrow().as_ref().is_some_and(|link| { let was = link.connected(); link.stop(); was }) }
}

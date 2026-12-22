//! "Ascolta insieme": everybody in the room hears the same song at the same point. Also chat, votes, host and "Sincronizza voci".
use super::{App, on_ui, playback::Effects, text::{clock, tr, trf}};
use crate::{ChatLine, Coming, Nav, PersonItem, Player, RecentRoom, Room};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde_json::{Value, json};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedPixelBuffer, Timer, TimerMode, VecModel};
use sonus::{db::{NewSong, Song}, link::{self, Kind, Link, News, parcels}, room::{self, Clocks, Peer, Rules, Sound, State as RoomState, Track, now_ms, voices::{self, Plan, Role}}};
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, path::{Path, PathBuf}, rc::Rc, sync::{Arc, Mutex}, time::{Duration, Instant}};

const COLORS: [u32; 8] = [0xFF1DB954, 0xFFE8115B, 0xFF8E8EE5, 0xFFF59B23, 0xFF27856A, 0xFFAF2896, 0xFF477D95, 0xFFD84000];
const ANIMALS: [&str; 20] = ["Volpe", "Lupo", "Gufo", "Panda", "Tigre", "Delfino", "Falco", "Koala", "Lince", "Orso", "Puma", "Corvo", "Fenice", "Drago", "Gatto", "Riccio", "Squalo", "Cobra", "Lemure", "Bisonte"];
const TINTS: [&str; 12] = ["Viola", "Blu", "Rosso", "Verde", "Nero", "Dorato", "Argento", "Cremisi", "Celeste", "Arancio", "Smeraldo", "Neon"];
struct Voice { session: String, partner: String, plan: Plan, taps: Vec<f64>, mine: Option<f64>, theirs: Option<f64>, status: &'static str, problem: String }
/// `null` until the friend's file has arrived or failed
type Files = Arc<Mutex<HashMap<String, Value>>>;
#[derive(Default)]
pub struct State {
    link: RefCell<Option<Arc<Link>>>, code: RefCell<Option<String>>, state: RefCell<Option<RoomState>>, version: Cell<i64>, peers: RefCell<HashMap<String, Peer>>, rules: RefCell<Rules>, clocks: RefCell<Clocks>,
    applying: Cell<u32>, waiting: Cell<bool>, sound: Cell<Option<Sound>>, seeked: Cell<bool>, joined: Cell<i64>, anchor: RefCell<Option<String>>, loading: Cell<bool>, acted: Cell<Option<Instant>>,
    tracks: RefCell<HashMap<i64, Track>>, files: Files, sent: Rc<RefCell<HashMap<String, (Instant, bool)>>>, covers: RefCell<HashSet<i64>>, attempts: Cell<u32>, up: RefCell<Vec<String>>, skip: RefCell<Option<String>>, skipped_for: RefCell<Option<String>>,
    publish: Timer, wait: Timer, retry: Timer, upload: Timer, second: Cell<Option<Instant>>, pinged: Cell<Option<Instant>>, cleaned: Cell<Option<Instant>>, chat: Rc<VecModel<ChatLine>>, voice: RefCell<Option<Voice>>, voice_end: Timer, faces: RefCell<HashMap<String, Image>>,
}
struct Applying<'a>(&'a Cell<u32>);
impl Drop for Applying<'_> { fn drop(&mut self) { self.0.set(self.0.get() - 1); } }

fn initials(name: &str) -> String { let text: String = name.split_whitespace().take(2).filter_map(|word| word.chars().next()).collect::<String>().to_uppercase(); if text.is_empty() { "?".into() } else { text } }
fn tint(name: &str) -> Color { use md5::Digest; let digest = md5::Md5::digest(if name.is_empty() { "?" } else { name }); Color::from_argb_encoded(COLORS[digest[15] as usize % 8]) }
fn picture(photo: &str) -> Option<Image> {
    // Written by others: only small pictures are opened
    if photo.is_empty() || photo.len() > 200_000 { return None; }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(BASE64_STANDARD.decode(photo).ok()?)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    reader.limits(limits);
    let picture = reader.decode().ok()?.resize_to_fill(96, 96, image::imageops::FilterType::Triangle).to_rgba8();
    Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(picture.as_raw(), 96, 96)))
}
fn sound_of(effects: &Effects) -> Sound { Sound { rate: effects.rate, keep_pitch: effects.keep_pitch, wet: effects.wet, size: effects.size } }

impl App {
    fn room_ui(&self) -> Room<'_> { self.ui.global::<Room>() }
    pub fn in_room(&self) -> bool { self.room.code.borrow().is_some() }
    fn my_id(&self) -> String {
        let known = self.settings.borrow().text("clientId").to_owned();
        if !known.is_empty() { return known; }
        let id = link::random_name(12);
        self.save_setting("clientId", id.as_str());
        id
    }
    pub fn my_name(&self) -> String {
        let known = self.settings.borrow().text("profileName").trim().to_owned();
        if !known.is_empty() { return known; }
        let [animal, color, number, _] = link::random::<4>();
        let (animal, color, number) = (tr(ANIMALS[animal as usize % ANIMALS.len()]), tr(TINTS[color as usize % TINTS.len()]), 10 + number % 90);
        let name = if super::text::english() { format!("{color} {animal} {number}") } else { format!("{animal} {color} {number}") };
        self.save_setting("profileName", name.as_str());
        name
    }
    fn host(&self) -> Option<String> { room::host(&self.room.rules.borrow(), &self.room.peers.borrow()).map(str::to_owned) }
    fn i_am_host(&self) -> bool { self.host().is_none_or(|host| host == self.my_id()) }
    /// Whether I can change what the room hears.
    fn room_allows(&self) -> bool { !self.in_room() || !self.room.rules.borrow().host_only || self.i_am_host() }
    /// Before everything the user does to the song or the queue.
    pub fn may_control(self: &Rc<Self>) -> bool {
        if self.room.applying.get() > 0 { return true; }
        self.room.acted.set(Some(Instant::now()));
        let allowed = self.room_allows();
        if !allowed { self.toast_tr("In questa stanza decide solo l'host"); }
        allowed
    }

    // ---------- entering and leaving ----------
    pub fn open_code(self: &Rc<Self>, text: &str) -> bool {
        let Some((kind, code)) = link::parse_code(text) else { self.toast_tr("Codice non valido"); return false };
        if kind == Kind::Playlist { self.add_shared(&code); return true; }
        self.go("rooms");
        if self.room.code.borrow().as_ref() == Some(&code) { self.toast_tr("Sei già in questa stanza"); return true; }
        self.toast_tr("Entro nella stanza...");
        self.enter(code, None);
        true
    }
    fn create_room(self: &Rc<Self>, name: &str) {
        let name = if name.trim().is_empty() { trf("Stanza di {}", &[&self.my_name()]) } else { name.trim().chars().take(40).collect() };
        self.enter(link::make_code(Kind::Room), Some(name));
        self.publish_state();
        self.copy_link(true);
    }
    fn enter(self: &Rc<Self>, code: String, create: Option<String>) {
        self.leave_room();
        let state = &self.room;
        state.version.set(0);
        state.joined.set(now_ms());
        state.waiting.set(create.is_none());
        state.chat.set_vec(Vec::new());
        *state.code.borrow_mut() = Some(code.clone());
        let link = { let code = code.clone(); Link::new(true, move |news| { let code = code.clone(); on_ui(move |app| if app.room.code.borrow().as_ref() == Some(&code) { app.room_news(news); }); }) };
        link.watch(&code, "#");
        link.set_will(Some((code.clone(), format!("presence/{}", self.my_id()))));
        *state.link.borrow_mut() = Some(link.clone());
        self.publish_presence();
        if let Some(name) = create { *state.rules.borrow_mut() = Rules { name, host: self.my_id(), version: 1, ..Default::default() }; self.publish_rules(); }
        else {
            // Nobody answers: the room is empty and starts from what I am hearing
            let app = Rc::downgrade(self);
            state.wait.start(TimerMode::SingleShot, Duration::from_secs(4), move || if let Some(app) = app.upgrade() && app.room.waiting.replace(false) { app.publish_state(); });
        }
        link.start();
        self.remember_room();
        self.room_shown();
        self.people_shown();
    }
    pub fn leave_room(self: &Rc<Self>) {
        let state = &self.room;
        let Some(code) = state.code.borrow_mut().take() else { return };
        self.stop_voices(true);
        if let Some(link) = state.link.borrow_mut().take() {
            link.clear(&code, &format!("presence/{}", self.my_id()));
            link.stop();
        }
        for timer in [&state.publish, &state.wait, &state.retry, &state.upload] { timer.stop(); }
        *state.state.borrow_mut() = None; state.peers.borrow_mut().clear(); *state.rules.borrow_mut() = Rules::default(); *state.clocks.borrow_mut() = Clocks::default();
        state.files.lock().unwrap_or_else(|error| error.into_inner()).clear(); state.sent.borrow_mut().clear(); state.up.borrow_mut().clear(); *state.skip.borrow_mut() = None; *state.anchor.borrow_mut() = None; state.waiting.set(false); state.attempts.set(0);
        if state.sound.take().is_some() { self.apply_effects(&self.effects()); self.effects_shown(); }
        self.room_shown();
        self.people_shown();
    }
    fn remember_room(&self) {
        let Some(code) = self.room.code.borrow().clone() else { return };
        let name = self.room.rules.borrow().name.clone();
        let mut rooms: Vec<Value> = self.settings.borrow().get("recentRooms").as_array().cloned().unwrap_or_default();
        let known = rooms.iter().position(|room| room["code"] == code).map(|place| rooms.remove(place));
        let name = if name.is_empty() { known.and_then(|room| room["name"].as_str().map(str::to_owned)).unwrap_or_default() } else { name };
        rooms.insert(0, json!({ "code": code, "name": name, "at": sonus::db::now() }));
        rooms.truncate(8);
        self.save_setting("recentRooms", rooms);
    }
    fn copy_link(self: &Rc<Self>, whole: bool) {
        let Some(code) = self.room.code.borrow().clone() else { return };
        let done = sonus::desktop::copy_text(&if whole { link::link_for(&code) } else { code }).map_err(anyhow::Error::from);
        if self.checked(done).is_some() { self.toast_tr(if whole { "Link copiato: mandalo ai tuoi amici" } else { "Codice copiato" }); }
    }
    fn send(&self, topic: &str, message: &Value, keep: bool) { if let (Some(link), Some(code)) = (self.room.link.borrow().as_ref(), self.room.code.borrow().as_ref()) { link.publish(code, topic, message, keep); } }
    fn tell(&self, peer: &str, kind: &str, mut message: Value) { message["type"] = kind.into(); message["from"] = self.my_id().into(); message["to"] = peer.into(); self.send("msg", &message, false); }
    fn publish_presence(&self) {
        let peer = Peer { id: self.my_id(), name: self.my_name(), photo: self.settings.borrow().text("profilePhoto").to_owned(), joined: self.room.joined.get(), app: 2, up: self.room.up.borrow().clone(), skip: self.room.skip.borrow().clone() };
        self.send(&format!("presence/{}", peer.id), &serde_json::to_value(&peer).unwrap_or_default(), true);
    }
    fn publish_rules(&self) { self.send("info", &serde_json::to_value(&*self.room.rules.borrow()).unwrap_or_default(), true); }
    fn change_rules(self: &Rc<Self>, change: impl FnOnce(&mut Rules)) {
        if !self.i_am_host() { return; }
        { let mut rules = self.room.rules.borrow_mut(); if rules.host.is_empty() || !self.room.peers.borrow().contains_key(&rules.host) { rules.host = self.my_id(); } change(&mut rules); rules.version += 1; }
        self.publish_rules();
        self.remember_room();
        self.room_shown();
        self.people_shown();
        self.voted_first();
    }

    // ---------- my changes ----------
    fn track_of(&self, song: &Song) -> Track { self.room.tracks.borrow().get(&song.id).cloned().unwrap_or_else(|| Track::of(song)) }
    fn key_of(&self, song: &Song) -> String { self.track_of(song).key }
    /// My own files get a number the others can wait for.
    fn file_number(&self, song: &Song) -> Option<String> {
        if song.stream_target().is_some() || (song.url.as_deref().is_some_and(|url| !url.is_empty()) && song.source != "cut") { return None; }
        let data = std::fs::metadata(&song.path).ok()?;
        let changed = data.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        use sha2::Digest;
        Some(sha2::Sha256::digest(format!("{}|{}|{changed}", song.path, data.len())).iter().take(12).map(|byte| format!("{byte:02x}")).collect())
    }
    /// Something changed here: a moment later, all together, the room hears about it.
    pub fn room_touched(self: &Rc<Self>, seeked: bool) {
        if !self.in_room() || self.room.applying.get() > 0 || self.room.waiting.get() { return; }
        if seeked { self.room.seeked.set(true); }
        let app = Rc::downgrade(self);
        self.room.publish.start(TimerMode::SingleShot, Duration::from_millis(80), move || if let Some(app) = app.upgrade() { app.publish_changes(); });
    }
    fn snapshot(&self) -> (Vec<Track>, i64, bool) {
        let queue = self.queue.borrow();
        let current = queue.index.map_or(-1, |index| index as i64);
        let first = (current - 100).max(0) as usize;
        let tracks = queue.items.iter().skip(first).take(400).map(|item| {
            let mut track = self.track_of(&item.song);
            if track.url.is_none() && let Some(number) = self.file_number(&item.song) { track.file = Some(number); track.extension = Path::new(&item.song.path).extension().map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase())); }
            track
        }).collect();
        (tracks, if current < 0 { -1 } else { current - first as i64 }, self.playback.playing.get())
    }
    fn publish_changes(self: &Rc<Self>) {
        if !self.in_room() || self.room.waiting.get() { return; }
        let seeked = self.room.seeked.replace(false);
        if !self.room_allows() { return self.check_drift(); }
        let (tracks, index, playing) = self.snapshot();
        if !seeked && let Some(state) = self.room.state.borrow().as_ref() {
            let same_song = index == state.index && tracks.iter().map(|track| &track.key).eq(state.queue.iter().map(|track| &track.key));
            if same_song && self.room.sound.get() == state.effects {
                if playing == state.playing { return; }
                // Stopped by itself, not by me: the room goes on and I come back to it
                if self.room.acted.get().is_none_or(|acted| acted.elapsed() > Duration::from_millis(2500)) { let app = Rc::downgrade(self); Timer::single_shot(Duration::ZERO, move || if let Some(app) = app.upgrade() { app.check_drift(); }); return; }
            }
        }
        self.publish_state();
    }
    fn publish_state(self: &Rc<Self>) {
        if !self.in_room() { return; }
        let (queue, index, playing) = self.snapshot();
        let state = &self.room;
        if state.sound.get().is_none() { state.sound.set(Some(sound_of(&self.effects()))); }
        let key = usize::try_from(index).ok().and_then(|index| queue.get(index)).map(|track| track.key.clone());
        let loading = playing && self.engine.borrow_mut().status().loading;
        let position = if loading {
            let going_on = state.state.borrow().as_ref().filter(|old| old.key() == key.as_deref()).map(|old| old.expected(now_ms(), state.clocks.borrow().offset(&old.by)));
            // The room starts it again when I can hear it too
            if going_on.is_none() { *state.anchor.borrow_mut() = key; }
            going_on.unwrap_or(0.0)
        } else { self.playback.position.get() * 1000.0 + self.delay() };
        state.version.set(state.version.get() + 1);
        let new = RoomState { queue, index, position: position.round(), playing, at: now_ms() as f64, effects: state.sound.get(), version: state.version.get(), by: self.my_id() };
        self.send("state", &serde_json::to_value(&new).unwrap_or_default(), true);
        sonus::log!("[Stanza] io: {} a {}s (v{})", if playing { "play" } else { "pausa" }, position as i64 / 1000, new.version);
        *state.state.borrow_mut() = Some(new);
        self.send_files();
        self.coming_shown();
    }
    /// Speed and reverb belong to the room while I am in one.
    pub fn room_effects(&self, mut effects: Effects) -> Effects { if self.in_room() && let Some(sound) = self.room.sound.get() { effects.rate = sound.rate; effects.keep_pitch = sound.keep_pitch; effects.wet = sound.wet; effects.size = sound.size; } effects }
    pub fn room_effects_changed(self: &Rc<Self>, effects: &Effects) -> bool {
        if !self.in_room() { return false; }
        if self.room_allows() { self.room.sound.set(Some(sound_of(effects))); self.room.acted.set(Some(Instant::now())); self.room_touched(false); }
        true
    }

    // ---------- what arrives ----------
    fn room_news(self: &Rc<Self>, news: News) {
        let (topic, content) = match news { News::Connected(_) => return self.room_shown(), News::Message { topic, content, .. } => (topic, content) };
        if let Some(peer) = topic.strip_prefix("presence/") { return self.presence(peer, content); }
        let Some(content) = content else { return };
        if let Some(number) = topic.strip_prefix("files/") { if content["failed"] == true || parcels::valid(&content) { self.room.files.lock().unwrap_or_else(|error| error.into_inner()).insert(number.to_owned(), content); } return; }
        match topic.as_str() {
            "state" => if let Ok(state) = serde_json::from_value(content) { self.remote_state(state); },
            "info" => if let Ok(rules) = serde_json::from_value::<Rules>(content) && rules.version > self.room.rules.borrow().version { self.new_rules(rules); },
            "msg" => self.message(content),
            _ => {}
        }
    }
    fn new_rules(self: &Rc<Self>, rules: Rules) {
        if rules.removed.contains(&self.my_id()) { self.leave_room(); return self.confirm(&tr("Sei fuori dalla stanza"), &tr("L'host ti ha rimosso da questa stanza."), &tr("Ho capito"), false, |_| {}); }
        *self.room.rules.borrow_mut() = rules;
        self.remember_room();
        self.room_shown();
        self.people_shown();
    }
    fn remote_state(self: &Rc<Self>, new: RoomState) {
        let (state, me) = (&self.room, self.my_id());
        state.version.set(state.version.get().max(new.version));
        if new.by == me && !state.waiting.get() { return; }
        if !state.waiting.get() && state.state.borrow().as_ref().is_some_and(|old| !new.newer_than(old)) { return; }
        {
            // Older apps cannot know that only the host decides: the host puts the room back
            let rules = state.rules.borrow();
            if rules.host_only && !state.waiting.get() && self.host().is_some_and(|host| host != new.by) && state.peers.borrow().contains_key(&new.by) {
                if self.i_am_host() { drop(rules); let app = Rc::downgrade(self); Timer::single_shot(Duration::from_millis(50), move || if let Some(app) = app.upgrade() { app.publish_state(); }); }
                return;
            }
        }
        state.waiting.set(false);
        state.wait.stop();
        state.publish.stop();
        state.retry.stop();
        state.attempts.set(0);
        state.seeked.set(false);
        let old = state.state.replace(Some(new.clone()));
        self.apply_state(&new);
        if let Some(old) = old {
            let who = state.peers.borrow().get(&new.by).map_or_else(|| tr("Qualcuno"), |peer| peer.name.clone());
            if new.key().is_some() && new.key() != old.key() { self.toast(&trf("{} ha messo \"{}\"", &[&who, &new.track().map(|track| track.title.clone()).unwrap_or_default()])); }
            else if new.playing != old.playing { self.toast(&trf(if new.playing { "{} ha ripreso" } else { "{} ha messo in pausa" }, &[&who])); }
        }
        self.fetch_covers();
        self.coming_shown();
    }
    /// Milliseconds: where my player should be now. Negative: not started yet for me.
    fn target(&self, state: &RoomState) -> f64 { state.expected(now_ms(), self.room.clocks.borrow().offset(&state.by)) - self.delay() }
    fn delay(&self) -> f64 { self.settings.borrow().float("roomDelayMs").clamp(0.0, 3000.0) }
    fn tolerance(&self) -> f64 { if self.settings.borrow().bool("roomPreciseSync") { 120.0 } else { 700.0 } }
    fn apply_state(self: &Rc<Self>, state: &RoomState) {
        self.room.applying.set(self.room.applying.get() + 1);
        let _applying = Applying(&self.room.applying);
        *self.room.anchor.borrow_mut() = None;
        if let Some(sound) = state.effects && self.room.sound.replace(Some(sound)) != Some(sound) { self.apply_effects(&self.effects()); self.effects_shown(); }
        let Some(track) = state.track() else { if self.playback.playing.get() && !state.playing { self.pause(); } return };
        let current = self.current();
        let same_song = current.as_ref().is_some_and(|song| self.key_of(song) == track.key);
        let same_queue = same_song && self.queue.borrow().index == Some(state.index as usize) && self.queue.borrow().items.iter().map(|item| self.key_of(&item.song)).eq(state.queue.iter().map(|track| track.key.clone()));
        if !same_queue {
            let songs: Vec<Song> = state.queue.iter().enumerate().filter_map(|(index, track)| if same_song && index as i64 == state.index { current.clone() } else { self.song_for(track) }).collect();
            if songs.len() != state.queue.len() { return; }
            { let mut queue = self.queue.borrow_mut(); let shuffle = queue.shuffle; queue.set(songs, Some(state.index as usize), Some(false)); queue.shuffle = shuffle; }
        }
        let target = self.target(state);
        if !same_song { self.play_current(target.max(0.0) / 1000.0, state.playing && target >= 0.0, 0.0); self.room.loading.set(state.playing); }
        else { self.follow(state, target); }
        if !same_queue { self.queue_changed(); }
    }
    /// The right song is there: play or pause and the right place.
    fn follow(self: &Rc<Self>, state: &RoomState, target: f64) {
        self.room.applying.set(self.room.applying.get() + 1);
        let _applying = Applying(&self.room.applying);
        let playing = self.playback.playing.get();
        if target < 0.0 { if playing { self.pause(); } self.seek(0.0); return; }
        if playing && self.engine.borrow_mut().status().loading && state.playing { return; }
        let length = self.playback.duration.get() * 1000.0;
        let away = (self.playback.position.get() * 1000.0 - target).abs() > self.tolerance();
        if state.playing && !playing {
            if length > 0.0 && target > length - 1500.0 { return; }
            if away { self.seek(target / 1000.0); }
            self.resume();
            self.room.loading.set(true);
        } else {
            if playing && !state.playing { self.pause(); }
            if away { self.seek(target / 1000.0); }
        }
    }
    fn check_drift(self: &Rc<Self>) {
        let Some(state) = self.room.state.borrow().clone() else { return };
        if self.room.applying.get() > 0 || self.room.waiting.get() || self.playback.loop_on.get() || self.room.publish.running() || self.room.retry.running() { return; }
        let Some(song) = self.current() else { return };
        if state.key() == Some(&self.key_of(&song)) { let target = self.target(&state); self.follow(&state, target); }
        else if !self.room_allows() { self.apply_state(&state); }
    }
    /// The same song in my library, otherwise a hidden one that is streamed.
    fn song_for(self: &Rc<Self>, track: &Track) -> Option<Song> {
        let db = self.db.borrow();
        let known = track.url.as_deref().and_then(|url| db.song_by_url(url).ok().flatten()).or_else(|| if track.title.is_empty() { None } else { db.find_song(&track.title, &track.artist).ok().flatten() });
        let song = known.or_else(|| {
            let target = match &track.file { Some(number) if track.url.is_none() => format!("roomfile:{number}|{}", track.target()), _ => track.target() };
            let title = if track.title.is_empty() { tr("Senza titolo") } else { track.title.clone() };
            let id = db.add_song(&NewSong { path: &format!("stream:{target}"), title: &title, artist: &track.artist, album: &track.album, duration: track.duration, cover: None, source: "stream", url: target.starts_with("http").then_some(&target), hidden: true }).ok()?;
            db.song(id).ok().flatten()
        })?;
        self.room.tracks.borrow_mut().insert(song.id, track.clone());
        Some(song)
    }
    fn fetch_covers(self: &Rc<Self>) {
        let (index, songs): (usize, Vec<Song>) = { let queue = self.queue.borrow(); (queue.index.unwrap_or(0), queue.items.iter().map(|item| item.song.clone()).collect()) };
        for song in songs.into_iter().skip(index).take(4).filter(|song| song.cover.is_none()) {
            let Some(video) = self.track_of(&song).url.as_deref().and_then(sonus::web::video_id).map(str::to_owned) else { continue };
            if !self.room.covers.borrow_mut().insert(song.id) { continue; }
            let covers = self.paths.covers();
            self.background(move || sonus::downloads::video_cover(&covers, &video), move |app, cover| if let Some(cover) = cover { let done = app.db.borrow().set_cover(song.id, &cover.to_string_lossy()); app.checked(done); app.reload_song(song.id); app.coming_shown(); });
        }
    }
    /// The song does not start here: the others go on, I try again by myself.
    pub fn room_retry(self: &Rc<Self>, title: &str) {
        let attempts = self.room.attempts.get() + 1;
        self.room.attempts.set(attempts);
        if attempts == 2 { self.toast(&trf("Non riesco a riprodurre \"{}\": riprovo da solo", &[title])); }
        let app = Rc::downgrade(self);
        self.room.retry.start(TimerMode::SingleShot, Duration::from_secs(if attempts == 1 { 2 } else { 15 }), move || {
            let Some(app) = app.upgrade() else { return };
            let state = app.room.state.borrow().clone();
            if let (Some(state), Some(song)) = (state, app.current()) && state.key() == Some(&app.key_of(&song)) {
                app.room.applying.set(app.room.applying.get() + 1);
                let _applying = Applying(&app.room.applying);
                let target = app.target(&state).max(0.0);
                app.play_current(target / 1000.0, state.playing, 0.0);
                app.room.loading.set(true);
            }
        });
    }

    /// Four times a second.
    pub(super) fn room_tick(self: &Rc<Self>) {
        self.shared_tick();
        if !self.in_room() { return; }
        let state = &self.room;
        if state.loading.get() || state.anchor.borrow().is_some() {
            let loading = self.playback.playing.get() && self.engine.borrow_mut().status().loading;
            if !loading && state.applying.get() == 0 {
                state.loading.set(false);
                let anchor = state.anchor.borrow_mut().take();
                let mine = state.state.borrow().as_ref().is_some_and(|room| room.by == self.my_id() && room.key() == anchor.as_deref());
                if anchor.is_some() && mine { self.publish_state(); } else { self.check_drift(); }
            }
        }
        let now = Instant::now();
        let every = |last: &Cell<Option<Instant>>, seconds: u64| { let due = last.get().is_none_or(|last| now - last >= Duration::from_secs(seconds)); if due { last.set(Some(now)); } due };
        if every(&state.second, 1) { self.check_drift(); self.voices_tick(); if self.page() == "rooms" { self.room_shown(); } }
        if every(&state.pinged, if self.settings.borrow().bool("roomPreciseSync") { 5 } else { 20 }) { self.ping_all(); }
        if every(&state.cleaned, 300) { let folder = self.paths.temp().join("room_files"); std::thread::spawn(move || parcels::clean(&folder, None)); self.send_files(); }
        if self.voice_running() { self.voices_tick(); }
    }
    fn ping_all(&self) { let me = self.my_id(); for peer in self.room.peers.borrow().keys().filter(|id| **id != me) { self.tell(peer, "ping", json!({ "t0": now_ms() })); } }

    // ---------- people ----------
    fn presence(self: &Rc<Self>, id: &str, content: Option<Value>) {
        let me = self.my_id();
        let Some(mut peer) = content.and_then(|content| serde_json::from_value::<Peer>(content).ok()) else {
            let gone = self.room.peers.borrow_mut().remove(id);
            self.room.clocks.borrow_mut().forget(id);
            if id == me { return self.publish_presence(); } // another start of mine closed badly
            if let Some(peer) = gone { self.notice(&trf("{} è uscito dalla stanza", &[&peer.name])); }
            return self.people_shown();
        };
        peer.id = id.to_owned();
        peer.name = if peer.name.is_empty() { tr("Ospite") } else { peer.name.chars().take(40).collect() };
        let removed = self.room.rules.borrow().removed.contains(&peer.id);
        if removed { return; }
        let (name, joined) = (peer.name.clone(), peer.joined);
        let old = self.room.peers.borrow_mut().insert(id.to_owned(), peer);
        if old.is_none() && id != me {
            if joined > self.room.joined.get() { self.notice(&trf("{} è entrato nella stanza", &[&name])); }
            self.tell(id, "ping", json!({ "t0": now_ms() }));
            let app = Rc::downgrade(self);
            self.room.upload.start(TimerMode::SingleShot, Duration::from_millis(500), move || if let Some(app) = app.upgrade() { app.send_files(); });
        }
        self.people_shown();
        self.voted_first();
        self.voted_skip();
    }
    fn message(self: &Rc<Self>, message: Value) {
        let (kind, from, me) = (message["type"].as_str().unwrap_or_default().to_owned(), message["from"].as_str().unwrap_or_default().to_owned(), self.my_id());
        if kind == "chat" { return self.chat(&from, &message); }
        if message["to"] != me.as_str() { return; }
        match kind.as_str() {
            "ping" => self.tell(&from, "pong", json!({ "t0": message["t0"], "t1": now_ms() })),
            "pong" => if let (Some(sent), Some(theirs)) = (message["t0"].as_f64(), message["t1"].as_f64()) { self.room.clocks.borrow_mut().pong(&from, sent as i64, theirs as i64, now_ms()); },
            kind if kind.starts_with("vsync_") => self.voice_message(kind, &from, &message),
            _ => {}
        }
    }
    fn face(&self, photo: &str) -> Image { self.room.faces.borrow_mut().entry(photo.to_owned()).or_insert_with(|| picture(photo).unwrap_or_default()).clone() }
    fn notice(self: &Rc<Self>, text: &str) { self.toast(text); self.add_line(ChatLine { text: text.into(), notice: true, ..Default::default() }); }
    fn add_line(&self, line: ChatLine) { let chat = &self.room.chat; if chat.row_count() >= 200 { chat.remove(0); } chat.push(line); let ui = self.room_ui(); ui.set_lines(chat.row_count() as i32); if self.page() != "rooms" || ui.get_tab() != 0 { ui.set_unread(true); } }
    fn chat(self: &Rc<Self>, from: &str, message: &Value) {
        let Some(peer) = self.room.peers.borrow().get(from).cloned() else { return };
        let text: String = message["text"].as_str().unwrap_or_default().chars().take(500).collect();
        let track = serde_json::from_value::<Track>(message["track"].clone()).ok().filter(|track| !track.title.is_empty());
        if text.trim().is_empty() && track.is_none() { return; }
        let mine = from == self.my_id();
        let shown = track.as_ref().map_or(text.clone(), |track| if track.artist.is_empty() { track.title.clone() } else { format!("{} · {}", track.title, track.artist) });
        if !mine && self.page() != "rooms" { self.toast(&format!("{}: {shown}", peer.name)); }
        self.add_line(ChatLine { name: peer.name.as_str().into(), text: shown.into(), photo: self.face(&peer.photo), initials: initials(&peer.name).into(), tint: tint(&peer.name), mine, song: track.map(|track| serde_json::to_string(&track).unwrap_or_default()).unwrap_or_default().into(), ..Default::default() });
    }
    /// When only the host decides, "add to queue" becomes a proposal in the chat. True when it did.
    pub fn suggest(self: &Rc<Self>, songs: &[Song]) -> bool {
        if self.room.applying.get() > 0 || self.room_allows() { return false; }
        for song in songs.iter().take(3) { self.send("msg", &json!({ "type": "chat", "from": self.my_id(), "at": now_ms(), "text": "", "track": self.track_of(song) }), false); }
        self.toast_tr("Proposta all'host");
        true
    }

    // ---------- votes ----------
    fn voted_first(self: &Rc<Self>) {
        if !self.in_room() || self.room.waiting.get() || !self.room.rules.borrow().voted_first || !self.i_am_host() { return; }
        let keys: Vec<String> = self.queue.borrow().items.iter().map(|item| self.key_of(&item.song)).collect();
        let Some(current) = self.queue.borrow().index else { return };
        let Some(order) = room::voted_order(&keys, current, &self.room.peers.borrow()) else { return };
        self.queue.borrow_mut().arrange(&order);
        self.queue_changed();
    }
    fn voted_skip(self: &Rc<Self>) {
        if self.room.waiting.get() || !self.i_am_host() { return; }
        let Some(key) = self.current().map(|song| self.key_of(&song)) else { return };
        let (votes, needed) = room::skip_votes(&self.room.peers.borrow(), &key);
        if votes < needed || self.room.skipped_for.replace(Some(key.clone())) == Some(key) { return; }
        self.notice(&tr("Canzone saltata: ha votato più di metà della stanza"));
        self.room.acted.set(Some(Instant::now()));
        self.next();
    }

    // ---------- my own files for the others ----------
    fn send_files(self: &Rc<Self>) {
        if !self.in_room() || self.room.peers.borrow().len() < 2 { return; }
        let songs: Vec<Song> = { let queue = self.queue.borrow(); queue.items.iter().skip(queue.index.unwrap_or(0)).take(2).map(|item| item.song.clone()).collect() };
        for song in songs {
            let Some(number) = self.file_number(&song) else { continue };
            // The hosts keep a file for an hour; after a refusal a while passes
            if self.room.sent.borrow().get(&number).is_some_and(|(at, worked)| at.elapsed() < Duration::from_secs(if *worked { 3000 } else { 600 })) { continue; }
            self.room.sent.borrow_mut().insert(number.clone(), (Instant::now(), true));
            let (path, name, code) = (PathBuf::from(&song.path), number.clone(), self.room.code.borrow().clone());
            self.background(move || { let (data, key, sha) = parcels::seal(&path)?; let url = parcels::upload(&data)?; anyhow::Ok(json!({ "id": name, "url": url, "key": key, "sha": sha, "ext": path.extension().map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase())), "at": sonus::db::now() as i64 })) }, move |app, done| {
                if *app.room.code.borrow() != code { return; }
                match done {
                    Ok(info) => { sonus::log!("[Stanza] file inviato agli altri"); app.send(&format!("files/{number}"), &info, true); }
                    Err(error) => {
                        sonus::log!("[Stanza] file non inviato: {error:#}");
                        app.send(&format!("files/{number}"), &json!({ "id": number, "failed": true }), true);
                        if app.room.sent.borrow_mut().insert(number, (Instant::now(), false)).is_none_or(|old| old.1) { app.toast_tr("Non riesco a mandare la canzone agli altri: la cercheranno su YouTube"); }
                    }
                }
            });
        }
    }
    /// Gives the loader the files that friends send. Runs outside the UI thread.
    fn receive_files(&self) {
        let (files, folder) = (self.room.files.clone(), self.paths.temp().join("room_files"));
        *self.loader.friends.lock().unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(move |number: &str| {
            let start = Instant::now();
            let info = loop {
                if let Some(info) = files.lock().unwrap_or_else(|error| error.into_inner()).get(number).cloned() { break info; }
                if start.elapsed() > Duration::from_secs(20) { return None; }
                std::thread::sleep(Duration::from_millis(250));
            };
            if info["failed"] == true { return None; }
            parcels::fetch(&folder, &info).inspect_err(|error| sonus::log!("[Stanza] file dell'amico: {error:#}")).ok()
        }));
    }

    // ---------- singing together ----------
    fn voice_running(&self) -> bool { self.room.voice.borrow().as_ref().is_some_and(|voice| voice.status == "running") }
    fn start_voices(self: &Rc<Self>, partner: &str) {
        if !self.in_room() || partner == self.my_id() { return; }
        self.stop_voices(true);
        let (session, plan) = (link::random_name(10), Plan::new(&self.my_id(), partner, now_ms() + voices::COUNTDOWN));
        self.tell(partner, "vsync_invite", json!({ "session": session, "plan": plan }));
        self.begin_voices(session, partner, plan);
    }
    fn begin_voices(self: &Rc<Self>, session: String, partner: &str, plan: Plan) {
        let me = self.my_id();
        let cues: Vec<(f64, bool)> = plan.phases.iter().enumerate().filter(|(index, _)| plan.role(*index, &me) != Role::Listen).flat_map(|(_, phase)| phase.beats.iter().enumerate().map(|(index, beat)| (beat / 1000.0, index == 0))).collect();
        let end = plan.end() - now_ms() as f64;
        let mut voice = Voice { session, partner: partner.to_owned(), plan, taps: Vec::new(), mine: None, theirs: None, status: "running", problem: String::new() };
        self.engine.borrow_mut().clear_cues();
        if self.engine.borrow_mut().schedule_cues(cues).is_err() { voice.status = "failed"; voice.problem = tr("La scheda audio non è disponibile"); }
        else { let app = Rc::downgrade(self); self.room.voice_end.start(TimerMode::SingleShot, Duration::from_millis(end.max(0.0) as u64), move || if let Some(app) = app.upgrade() { app.measure_voices(); }); }
        *self.room.voice.borrow_mut() = Some(voice);
        self.voices_shown();
    }
    pub fn voice_tap(&self) -> bool {
        let mut voice = self.room.voice.borrow_mut();
        let Some(voice) = voice.as_mut().filter(|voice| voice.status == "running") else { return false };
        voice.taps.push(sonus::db::now() * 1000.0);
        let ui = self.room_ui();
        ui.set_taps(ui.get_taps() + 1);
        true
    }
    fn measure_voices(self: &Rc<Self>) {
        let (partner, session, need, problem) = {
            let me = self.my_id();
            let mut voice = self.room.voice.borrow_mut();
            let Some(voice) = voice.as_mut().filter(|voice| voice.status == "running") else { return };
            let beats = |role: Role| (0..3).find(|index| voice.plan.role(*index, &me) == role).map(|index| voice.plan.phases[index].beats.clone()).unwrap_or_default();
            let (own, heard) = (voices::measure(&voice.taps, &beats(Role::Click), voice.plan.beat), voices::measure(&voice.taps, &beats(Role::Listen), voice.plan.beat));
            match (own, heard) { (Ok(own), Ok(heard)) => { voice.mine = Some((heard - own).clamp(-3000.0, 3000.0).round()); voice.status = "waiting"; } (Err(problem), _) | (_, Err(problem)) => { voice.status = "failed"; voice.problem = tr(problem); } }
            (voice.partner.clone(), voice.session.clone(), voice.mine, voice.problem.clone())
        };
        self.tell(&partner, "vsync_result", json!({ "session": session, "need": need, "error": if problem.is_empty() { Value::Null } else { problem.into() } }));
        self.voices_ready();
    }
    fn voices_ready(self: &Rc<Self>) { if let Some(voice) = self.room.voice.borrow_mut().as_mut().filter(|voice| voice.status == "waiting" && voice.theirs.is_some()) { voice.status = "done"; } self.voices_shown(); }
    fn apply_voices(self: &Rc<Self>, mode: &str) {
        let found = self.room.voice.borrow().as_ref().filter(|voice| voice.status == "done").and_then(|voice| Some((voices::delays(mode, voice.mine?, voice.theirs?), voice.partner.clone(), voice.session.clone())));
        let Some(((mine, theirs), partner, session)) = found else { return };
        self.tell(&partner, "vsync_apply", json!({ "session": session, "delay": theirs, "mode": mode }));
        self.voice_delay(mine);
    }
    fn voice_delay(self: &Rc<Self>, delay: i64) {
        self.save_setting("roomDelayMs", delay);
        self.save_setting("roomPreciseSync", true);
        self.ping_all();
        *self.room.voice.borrow_mut() = None;
        self.voices_shown();
        self.room_shown();
        self.check_drift();
        self.toast(&if delay > 0 { trf("Voci sincronizzate: il tuo ritardo ora è {} s", &[&format!("+{:.2}", delay as f64 / 1000.0)]) } else { tr("Voci sincronizzate: per te nessun ritardo") });
    }
    fn stop_voices(self: &Rc<Self>, tell: bool) {
        let Some(voice) = self.room.voice.borrow_mut().take() else { return };
        self.room.voice_end.stop();
        self.engine.borrow_mut().clear_cues();
        if tell && voice.status != "failed" { self.tell(&voice.partner, "vsync_cancel", json!({ "session": voice.session })); }
        self.voices_shown();
    }
    fn voice_message(self: &Rc<Self>, kind: &str, from: &str, message: &Value) {
        let name = self.room.peers.borrow().get(from).map_or_else(|| tr("Qualcuno"), |peer| peer.name.clone());
        if kind == "vsync_invite" {
            let Ok(plan) = serde_json::from_value::<Plan>(message["plan"].clone()) else { return };
            if !plan.valid() || plan.partner != self.my_id() { return; }
            self.stop_voices(false);
            let offset = self.room.clocks.borrow().offset(from);
            self.begin_voices(message["session"].as_str().unwrap_or_default().to_owned(), from, plan.in_my_clock(offset));
            self.go("rooms");
            return self.toast(&trf("{} vuole sincronizzare le voci", &[&name]));
        }
        if self.room.voice.borrow().as_ref().is_none_or(|voice| message["session"] != voice.session.as_str() || voice.partner != from) { return; }
        match kind {
            "vsync_result" => {
                { let mut voice = self.room.voice.borrow_mut(); let Some(voice) = voice.as_mut() else { return }; match message["need"].as_f64().filter(|_| message["error"].is_null()) { Some(need) => voice.theirs = Some(need), None => { voice.status = "failed"; voice.problem = format!("{name}: {}", message["error"].as_str().unwrap_or("?")); } } }
                self.voices_ready();
            }
            "vsync_apply" => self.voice_delay((message["delay"].as_f64().unwrap_or(0.0) as i64).clamp(0, 3000)),
            "vsync_cancel" => { self.stop_voices(false); self.toast(&trf("{} ha annullato la sincronizzazione delle voci", &[&name])); }
            _ => {}
        }
    }
    fn voices_shown(&self) {
        let ui = self.room_ui();
        let voice = self.room.voice.borrow();
        let Some(voice) = voice.as_ref() else { return ui.set_voice(Default::default()) };
        ui.set_voice(voice.status.into());
        ui.set_voice_problem(voice.problem.as_str().into());
        ui.set_voice_partner(self.room.peers.borrow().get(&voice.partner).map(|peer| peer.name.clone()).unwrap_or_default().into());
        if let (Some(mine), Some(theirs)) = (voice.mine, voice.theirs) {
            let text = |mode: &str| { let (me, them) = voices::mismatch(mode, mine, theirs); trf("Tu lo senti a {} ms, lui a {} ms", &[&me.to_string(), &them.to_string()]) };
            ui.set_voice_me(text("me").into()); ui.set_voice_them(text("them").into()); ui.set_voice_half(text("half").into());
        }
        drop(ui);
        self.voice_step(voice);
    }
    fn voice_step(&self, voice: &Voice) {
        let (ui, me, now) = (self.room_ui(), self.my_id(), now_ms() as f64);
        let phase = voice.plan.phases.iter().position(|phase| now < phase.beats.last().copied().unwrap_or(0.0) + voice.plan.beat).unwrap_or(2);
        let (first, role) = (voice.plan.phases[phase].beats[0], voice.plan.role(phase, &me));
        if ui.get_voice_step() != phase as i32 { ui.set_taps(0); ui.set_voice_step(phase as i32); }
        ui.set_voice_role(match role { Role::Click => 0, Role::Sing => 1, Role::Listen => 2 });
        ui.set_voice_count(if now < first { format!("{}", ((first - now) / 1000.0).ceil() as i64) } else { String::new() }.into());
    }
    fn voices_tick(&self) { if let Some(voice) = self.room.voice.borrow().as_ref().filter(|voice| voice.status == "running") { self.voice_step(voice); } }

    // ---------- on screen ----------
    pub fn room_report(&self) -> String {
        if !self.in_room() { return "room=no".into(); }
        let link = self.room.link.borrow();
        format!("room=yes people={} connected={} error={} queue={}", self.room.peers.borrow().len(), link.as_ref().is_some_and(|link| link.connected()), link.as_ref().map(|link| link.problem()).unwrap_or_default(), self.room.state.borrow().as_ref().map_or(0, |state| state.queue.len()))
    }
    pub fn room_shown(&self) {
        let (ui, nav, rules, settings) = (self.room_ui(), self.ui.global::<Nav>(), self.room.rules.borrow(), self.settings.borrow());
        let code = self.room.code.borrow().clone().unwrap_or_default();
        nav.set_room(code.as_str().into());
        ui.set_code(code.as_str().into());
        ui.set_name(if rules.name.is_empty() { tr("Stanza") } else { rules.name.clone() }.into());
        ui.set_connected(self.room.link.borrow().as_ref().is_some_and(|link| link.connected()));
        ui.set_host_only(rules.host_only); ui.set_voted_first(rules.voted_first); ui.set_removed(rules.removed.len() as i32);
        let delay = settings.float("roomDelayMs").clamp(0.0, 3000.0) as f32;
        ui.set_delay(delay / 3000.0);
        ui.set_delay_text(if delay > 0.0 { format!("+{:.2} s", delay / 1000.0) } else { tr("Nessuno") }.into());
        ui.set_precise(settings.bool("roomPreciseSync"));
        let photo = settings.text("profilePhoto").to_owned();
        let recents: Vec<RecentRoom> = settings.get("recentRooms").as_array().into_iter().flatten().filter_map(|room| Some(RecentRoom { code: room["code"].as_str()?.into(), name: room["name"].as_str().filter(|name| !name.is_empty()).map_or_else(|| tr("Stanza"), str::to_owned).into(), when: super::text::ago(room["at"].as_f64().unwrap_or(0.0)).into() })).collect();
        drop(settings);
        if ui.get_recents().row_count() != recents.len() || !ui.get_recents().iter().eq(recents.iter().cloned()) { ui.set_recents(ModelRc::new(VecModel::from(recents))); }
        let name = self.my_name();
        ui.set_my_initials(initials(&name).into()); ui.set_my_tint(tint(&name)); ui.set_my_photo(self.face(&photo));
        if !ui.get_editing() { ui.set_my_name(name.into()); }
        let host = self.i_am_host();
        ui.set_host(host);
        self.ui.global::<Player>().set_locked(!code.is_empty() && rules.host_only && !host);
        self.ui.global::<Player>().set_in_room(!code.is_empty());
    }
    pub fn people_shown(&self) {
        let (me, host) = (self.my_id(), self.host());
        let clocks = self.room.clocks.borrow();
        let mut people: Vec<Peer> = self.room.peers.borrow().values().cloned().collect();
        people.sort_by_key(|peer| (peer.joined, peer.id.clone()));
        self.ui.global::<Nav>().set_room_people(people.len() as i32);
        let shown: Vec<PersonItem> = people.into_iter().map(|peer| PersonItem { id: peer.id.as_str().into(), name: peer.name.as_str().into(), photo: self.face(&peer.photo), initials: initials(&peer.name).into(), tint: tint(&peer.name), host: host.as_ref() == Some(&peer.id), me: peer.id == me, old: peer.app < 2, ping: clocks.trip(&peer.id).map(|trip| format!("{trip} ms")).unwrap_or_default().into() }).collect();
        self.room_ui().set_people(ModelRc::new(VecModel::from(shown)));
        self.room_shown();
        self.coming_shown();
    }
    /// The song that plays and what comes next, with the votes.
    pub fn coming_shown(&self) {
        if !self.in_room() { return; }
        let (ui, peers, up, queue) = (self.room_ui(), self.room.peers.borrow(), self.room.up.borrow(), self.queue.borrow());
        let first = queue.index.map_or(0, |index| index + 1);
        let coming: Vec<Coming> = queue.items.iter().skip(first).take(60).map(|item| { let key = self.key_of(&item.song); Coming { title: item.song.title.as_str().into(), artist: item.song.artist.as_str().into(), length: clock(item.song.duration).into(), picture: self.pictures.get(item.song.cover.as_deref(), 96), votes: room::votes(&peers, &key) as i32, voted: up.contains(&key), key: key.into() } }).collect();
        ui.set_coming(ModelRc::new(VecModel::from(coming)));
        let key = queue.current().map(|song| self.key_of(song)).unwrap_or_default();
        let (votes, needed) = room::skip_votes(&peers, &key);
        ui.set_skip_votes(votes as i32); ui.set_skip_needed(needed as i32); ui.set_skipped(self.room.skip.borrow().as_deref() == Some(&key));
    }
    pub(super) fn bind_room(self: &Rc<Self>) {
        self.receive_files();
        let ui = self.room_ui();
        ui.set_chat(ModelRc::from(self.room.chat.clone()));
        ui.on_create(self.hook1(|app, name: slint::SharedString| app.create_room(&name)));
        ui.on_join(self.hook1(|app, text: slint::SharedString| { if app.open_code(&text) { app.room_ui().set_typed(Default::default()); } }));
        ui.on_leave(self.hook(|app| app.leave_room()));
        ui.on_copy(self.hook1(|app, whole: bool| app.copy_link(whole)));
        ui.on_rename(self.hook(|app| { let name = app.room.rules.borrow().name.clone(); app.ask_text(&tr("Nome della stanza"), &name, "", |app, name| { let name: String = name.chars().take(40).collect(); app.change_rules(|rules| rules.name = name); }); }));
        ui.on_set_host_only(self.hook1(|app, on: bool| app.change_rules(|rules| rules.host_only = on)));
        ui.on_set_voted_first(self.hook1(|app, on: bool| app.change_rules(|rules| rules.voted_first = on)));
        ui.on_give_host(self.hook1(|app, id: slint::SharedString| app.change_rules(|rules| rules.host = id.into())));
        ui.on_readmit(self.hook(|app| app.change_rules(|rules| rules.removed.clear())));
        ui.on_remove(self.hook1(|app, id: slint::SharedString| { let name = app.room.peers.borrow().get(id.as_str()).map(|peer| peer.name.clone()).unwrap_or_default(); app.confirm(&trf("Rimuovere {}?", &[&name]), &tr("Uscirà dalla stanza e non potrà rientrare finché non lo riammetti."), &tr("Rimuovi"), true, move |app| {
            app.change_rules(|rules| if !rules.removed.iter().any(|known| *known == id.as_str()) { rules.removed.push(id.to_string()); });
            if let (Some(link), Some(code)) = (app.room.link.borrow().as_ref(), app.room.code.borrow().as_ref()) { link.clear(code, &format!("presence/{id}")); }
        }); }));
        ui.on_set_delay(self.hook1(|app, part: f32| { app.save_setting("roomDelayMs", (part as f64 * 60.0).round() as i64 * 50); app.room_shown(); app.check_drift(); }));
        ui.on_set_precise(self.hook1(|app, on: bool| { app.save_setting("roomPreciseSync", on); app.ping_all(); }));
        ui.on_say(self.hook1(|app, text: slint::SharedString| if !text.trim().is_empty() { let text: String = text.trim().chars().take(500).collect(); app.send("msg", &json!({ "type": "chat", "from": app.my_id(), "at": now_ms(), "text": text }), false); }));
        ui.on_take(self.hook1(|app, track: slint::SharedString| if let Ok(track) = serde_json::from_str::<Track>(&track) && app.may_control() && let Some(song) = app.song_for(&track) { app.add_to_queue(vec![song]); }));
        ui.on_vote(self.hook1(|app, key: slint::SharedString| { { let mut up = app.room.up.borrow_mut(); if let Some(place) = up.iter().position(|known| *known == key.as_str()) { up.remove(place); } else { up.push(key.to_string()); if up.len() > 60 { up.remove(0); } } } app.publish_presence(); }));
        ui.on_vote_skip(self.hook(|app| { let key = app.current().map(|song| app.key_of(&song)); { let mut skip = app.room.skip.borrow_mut(); *skip = if *skip == key { None } else { key }; } app.publish_presence(); app.coming_shown(); }));
        ui.on_save_name(self.hook1(|app, name: slint::SharedString| { let name: String = name.trim().chars().take(32).collect(); app.save_setting("profileName", name); app.room_ui().set_editing(false); app.room_shown(); app.publish_presence(); app.refresh_page(false); app.focus(); }));
        ui.on_choose_photo(self.hook(|app| app.pick_file("Immagini", &["png", "jpg", "jpeg", "webp", "bmp"], |app, path| {
            app.background(move || { let picture = image::ImageReader::open(path)?.with_guessed_format()?.decode()?.resize_to_fill(96, 96, image::imageops::FilterType::Lanczos3).to_rgb8(); let mut data = Vec::new(); image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 82).encode_image(&picture)?; anyhow::Ok(BASE64_STANDARD.encode(data)) }, |app, photo| if let Some(photo) = app.checked(photo) { app.save_setting("profilePhoto", photo); app.room_shown(); app.publish_presence(); });
        })));
        ui.on_remove_photo(self.hook(|app| { app.save_setting("profilePhoto", ""); app.room_shown(); app.publish_presence(); }));
        ui.on_voices(self.hook1(|app, id: slint::SharedString| app.start_voices(&id)));
        ui.on_tap(self.hook(|app| { app.voice_tap(); }));
        ui.on_voice_apply(self.hook1(|app, mode: slint::SharedString| app.apply_voices(&mode)));
        ui.on_voice_stop(self.hook(|app| app.stop_voices(true)));
        ui.on_diagnostics(self.hook(|app| app.copy_diagnostics()));
        self.room_shown();
    }
}
#[cfg(debug_assertions)]
impl App {
    pub fn debug_room(&self) -> String {
        let (ui, state) = (self.room_ui(), self.room.state.borrow());
        let target = state.as_ref().map_or(0.0, |state| self.target(state));
        let queue: Vec<String> = self.queue.borrow().items.iter().take(5).map(|item| item.song.title.chars().take(14).collect()).collect();
        format!("host={} locked={} song={:?} playing={} at={:.2} drift={:.0}ms version={} queue={queue:?} chat={:?} skip={}/{}", ui.get_host(), self.ui.global::<Player>().get_locked(), self.current().map(|song| song.title), self.playback.playing.get(), self.playback.position.get(), self.playback.position.get() * 1000.0 - target, self.room.version.get(), self.room.chat.iter().map(|line| line.text.to_string()).collect::<Vec<_>>(), ui.get_skip_votes(), ui.get_skip_needed())
    }
}

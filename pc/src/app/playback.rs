//! Playing: the queue decides what, the engine plays it, this keeps both and the interface together.
use super::{App, rows::Row, text::{clock, tr, trf}};
use crate::Player;
use serde_json::{Value, json};
use slint::ComponentHandle;
use sonus::{db::Song, queue::{Repeat, Step}};
use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

#[derive(Clone, Debug, PartialEq)]
pub struct Effects { pub rate: f64, pub keep_pitch: bool, pub wet: f64, pub size: f64, pub bass: f64 }
impl Default for Effects { fn default() -> Self { Self { rate: 1.0, keep_pitch: true, wet: 0.0, size: 1.8, bass: 0.0 } } }
impl Effects {
    /// Same names as 1.x, in the settings and in the rooms
    pub fn read(value: &Value) -> Self {
        let (standard, number) = (Self::default(), |key: &str| value.get(key).and_then(Value::as_f64));
        Self { rate: number("rate").unwrap_or(standard.rate).clamp(0.5, 2.0), keep_pitch: value.get("keepPitch").and_then(Value::as_bool).unwrap_or(true), wet: number("reverbWet").unwrap_or(0.0).clamp(0.0, 1.0),
            size: number("reverbSize").unwrap_or(standard.size).clamp(0.3, 6.0), bass: number("bassBoost").unwrap_or(0.0).clamp(0.0, 1.0) }
    }
    pub fn write(&self) -> Value { json!({ "rate": self.rate, "keepPitch": self.keep_pitch, "reverbWet": self.wet, "reverbSize": self.size, "bassBoost": self.bass }) }
    pub fn audible(&self) -> bool { (self.rate - 1.0).abs() > 0.004 || self.wet > 0.004 || self.bass > 0.004 }
}

#[derive(Default)]
pub struct State {
    pub position: Cell<f64>, pub duration: Cell<f64>, pub volume: Cell<f32>, pub muted: Cell<bool>, pub playing: Cell<bool>,
    /// The song is chosen but not opened yet (after starting the app, or after a long pause)
    pub waiting: Cell<bool>, pub loop_range: Cell<(Option<f64>, Option<f64>)>, pub loop_on: Cell<bool>, pub stop_after: Cell<bool>,
    listen: Cell<Option<(i64, i64)>>, heard: Cell<i64>, heard_at: Cell<Option<Instant>>,
    failures: Cell<u32>, retried: Cell<bool>, shown: Cell<Option<Instant>>, paused_at: Cell<Option<Instant>>, preloaded: Cell<bool>, saved: Cell<Option<Instant>>, slow: Cell<Option<Instant>>, second: Cell<i64>,
    picture: RefCell<Option<String>>,
}

impl App {
    pub fn current(&self) -> Option<Song> { self.queue.borrow().current().cloned() }
    pub fn effects(&self) -> Effects { { let own = Effects::read(self.settings.borrow().get("effects")); self.room_effects(own) } }
    pub fn set_effects(self: &Rc<Self>, effects: &Effects) {
        // In a room only the bass is mine
        if self.room_effects_changed(effects) { let mut own = Effects::read(self.settings.borrow().get("effects")); own.bass = effects.bass; self.save_setting("effects", own.write()); } else { self.save_setting("effects", effects.write()); }
        self.apply_effects(&self.effects());
    }
    pub fn apply_effects(&self, effects: &Effects) {
        let mut engine = self.engine.borrow_mut();
        engine.set_speed(effects.rate, effects.keep_pitch);
        engine.set_reverb(effects.wet, effects.size);
        engine.set_bass(effects.bass);
        drop(engine);
        self.ui.global::<Player>().set_effects_on(effects.audible());
    }
    pub fn apply_equalizer(&self) {
        let settings = self.settings.borrow();
        let mut gains = [0.0; 10];
        if let Some(saved) = settings.get("eqGains").as_array() { for (gain, value) in gains.iter_mut().zip(saved) { *gain = value.as_f64().unwrap_or(0.0); } }
        let mut engine = self.engine.borrow_mut();
        engine.set_equalizer(&gains, settings.float("eqPreamp"), settings.bool("eqEnabled"));
        engine.set_balance((settings.float("eqBalance") / 100.0) as f32);
        engine.set_song_fades(settings.bool("fxSongFade"));
    }

    pub(super) fn restore_session(self: &Rc<Self>) {
        let (ids, last, position, volume, muted, shuffle, repeat) = {
            let settings = self.settings.borrow();
            let ids: Vec<i64> = settings.get("lastQueue").as_array().map(|ids| ids.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
            (ids, settings.get("lastSongId").as_i64(), settings.float("lastPosition") / 1000.0, settings.int("volume"), settings.bool("muted"), settings.bool("shuffle"), settings.int("repeatMode"))
        };
        self.playback.muted.set(muted);
        self.set_volume_only(volume as f32 / 100.0);
        self.apply_effects(&self.effects());
        self.apply_equalizer();
        let songs = self.checked(self.db.borrow().songs_by_ids(&ids)).unwrap_or_default();
        {
            let mut queue = self.queue.borrow_mut();
            queue.repeat = Repeat::from_number(repeat);
            let start = songs.iter().position(|song| Some(song.id) == last);
            // The saved order is already the shuffled one
            queue.set(songs, Some(start.unwrap_or(0)), Some(false));
            queue.shuffle = shuffle;
        }
        self.playback.position.set(position);
        self.playback.waiting.set(true);
        self.song_shown();
        self.queue_changed();
        self.modes_shown();
        if let Some(song) = self.current() { let loader = self.loader.clone(); std::thread::spawn(move || loader.preload(&[song])); }
    }

    // ---------- starting songs ----------
    pub fn play_songs(self: &Rc<Self>, songs: Vec<Song>, start: Option<usize>, shuffle: Option<bool>) {
        if songs.is_empty() || !self.may_control() { return; }
        self.queue.borrow_mut().set(songs, start, shuffle);
        self.modes_shown();
        self.play_current(0.0, true, 0.0);
        self.queue_changed();
    }
    pub fn play_current(self: &Rc<Self>, at: f64, play: bool, crossfade: f64) {
        self.save_listened(true);
        let Some(song) = self.current() else { return self.stop() };
        let state = &self.playback;
        state.position.set(at);
        state.duration.set(song.duration);
        state.retried.set(false);
        state.preloaded.set(false);
        state.loop_range.set((None, None));
        state.loop_on.set(false);
        self.open(&song, at, play, crossfade);
        self.song_shown();
        self.room_touched(false);
    }
    fn open(self: &Rc<Self>, song: &Song, at: f64, play: bool, crossfade: f64) {
        self.playback.waiting.set(!play);
        self.playback.playing.set(play);
        if play {
            let result = self.engine.borrow_mut().load(self.loader.opener(song), at, song.duration, crossfade, true);
            if self.checked(result).is_none() { self.playback.playing.set(false); }
            self.apply_loop();
        } else { self.engine.borrow_mut().unload(); }
        self.show_position(true);
    }
    pub fn stop(self: &Rc<Self>) {
        self.save_listened(true);
        self.engine.borrow_mut().unload();
        self.playback.playing.set(false);
        self.playback.waiting.set(true);
        self.playback.position.set(0.0);
        self.song_shown();
    }
    pub fn toggle(self: &Rc<Self>) { if !self.may_control() { return; } if self.playback.playing.get() { self.pause() } else { self.resume() } }
    pub fn pause(self: &Rc<Self>) {
        self.engine.borrow_mut().pause();
        self.playback.playing.set(false);
        self.playback.paused_at.set(Some(Instant::now()));
        self.save_listened(false);
        self.show_position(true);
        self.room_touched(false);
    }
    pub fn resume(self: &Rc<Self>) {
        let Some(song) = self.current() else {
            let songs = self.checked(self.db.borrow().all_songs()).unwrap_or_default();
            return self.play_songs(songs, None, None);
        };
        if self.playback.waiting.get() { self.open(&song, self.playback.position.get(), true, 0.0); self.room_touched(false); return; }
        let ended = self.engine.borrow_mut().status().ended;
        if ended { self.engine.borrow_mut().seek(0.0); }
        let result = self.engine.borrow_mut().play();
        self.playback.playing.set(self.checked(result).is_some());
        self.show_position(true);
        self.room_touched(false);
    }
    pub fn next(self: &Rc<Self>) { if self.may_control() { self.advance(false, 0.0); } }
    fn advance(self: &Rc<Self>, automatic: bool, crossfade: f64) {
        let step = self.queue.borrow_mut().next(automatic);
        match step { Step::Play => self.play_current(0.0, true, crossfade), Step::ShowPaused => self.play_current(0.0, false, 0.0), Step::Stop => { self.save_listened(true); self.engine.borrow_mut().pause(); self.playback.playing.set(false); self.show_position(true); } }
        self.queue_changed();
    }
    pub fn previous(self: &Rc<Self>) {
        if !self.may_control() { return; }
        if self.playback.position.get() > 3.0 || !self.queue.borrow_mut().previous() { return self.seek(0.0); }
        self.play_current(0.0, self.playback.playing.get(), 0.0);
        self.queue_changed();
    }
    pub fn jump(self: &Rc<Self>, index: usize) { if self.may_control() && self.queue.borrow_mut().jump(index) { self.play_current(0.0, true, 0.0); self.queue_changed(); } }
    pub fn seek(self: &Rc<Self>, seconds: f64) { if self.may_control() { self.seek_now(seconds); } }
    fn seek_now(self: &Rc<Self>, seconds: f64) {
        let end = self.playback.duration.get();
        let seconds = if end > 0.0 { seconds.clamp(0.0, (end - 0.2).max(0.0)) } else { seconds.max(0.0) };
        self.playback.position.set(seconds);
        if !self.playback.waiting.get() { self.engine.borrow_mut().seek(seconds); }
        self.show_position(true);
        self.room_touched(true);
    }
    pub fn seek_by(self: &Rc<Self>, seconds: f64) { self.seek(self.playback.position.get() + seconds); }

    fn apply_loop(&self) {
        let range = match self.playback.loop_range.get() { (Some(from), Some(to)) if self.playback.loop_on.get() => Some((from, to)), _ => None };
        self.engine.borrow_mut().set_loop(range);
    }
    pub fn set_loop(self: &Rc<Self>, from: Option<f64>, to: Option<f64>, on: bool) {
        self.playback.loop_range.set((from, to));
        self.playback.loop_on.set(on);
        self.apply_loop();
        self.show_position(true);
    }

    // ---------- volume and modes ----------
    fn set_volume_only(&self, volume: f32) {
        self.playback.volume.set(volume.clamp(0.0, 1.0));
        let loudness = if self.playback.muted.get() { 0.0 } else { self.playback.volume.get().powi(2) };
        self.engine.borrow_mut().set_volume(loudness);
        let player = self.ui.global::<Player>();
        player.set_volume(self.playback.volume.get());
        player.set_muted(self.playback.muted.get());
    }
    pub fn set_volume(&self, volume: f32) { self.playback.muted.set(false); self.set_volume_only(volume); }
    pub fn toggle_mute(&self) { self.playback.muted.set(!self.playback.muted.get()); self.set_volume_only(self.playback.volume.get()); }
    pub fn toggle_shuffle(self: &Rc<Self>) { if !self.may_control() { return; } { let mut queue = self.queue.borrow_mut(); let shuffle = !queue.shuffle; queue.set_shuffle(shuffle); } self.modes_shown(); self.queue_changed(); }
    pub fn cycle_repeat(&self) { { let mut queue = self.queue.borrow_mut(); queue.repeat = queue.repeat.next(); } self.modes_shown(); }
    fn modes_shown(&self) { let (queue, player) = (self.queue.borrow(), self.ui.global::<Player>()); player.set_shuffle(queue.shuffle); player.set_repeat(queue.repeat.number() as i32); }
    pub fn toggle_favorite(self: &Rc<Self>) { if let Some(song) = self.current() { let favorite = !song.favorite; self.set_favorites(&[song], favorite); } }

    // ---------- keeping everything together ----------
    /// Called 25 times a second; most calls only look at the engine.
    pub(super) fn player_tick(self: &Rc<Self>) {
        let state = &self.playback;
        let now = Instant::now();
        if state.saved.get().is_none_or(|saved| now - saved > Duration::from_secs(30)) { if state.saved.replace(Some(now)).is_some() { self.save_session(); } }
        if state.slow.get().is_none_or(|slow| now - slow > Duration::from_millis(250)) { state.slow.set(Some(now)); self.sleep_tick(); self.panel_tick(); self.stage_tick(); self.system_tick(); self.room_tick(); self.account_tick(); }
        if state.waiting.get() { return; }
        if !state.playing.get() {
            // Give the sound card and the memory back after three minutes of silence
            if !self.in_room() && state.paused_at.get().is_some_and(|paused| now - paused > Duration::from_secs(180)) { state.waiting.set(true); state.paused_at.set(None); self.engine.borrow_mut().unload(); }
            return;
        }
        let status = self.engine.borrow_mut().status();
        if let Some(error) = status.error { return self.failed(&error); }
        state.position.set(status.position);
        if status.duration > 0.0 && (status.duration - state.duration.get()).abs() > 0.5 {
            state.duration.set(status.duration);
            if let Some(mut song) = self.current() && song.id > 0 && song.duration < 1.0 { song.duration = status.duration; let _ = self.db.borrow().set_duration(song.id, status.duration); self.song_changed(&song); }
        }
        if !status.loading && status.position > 1.0 { state.failures.set(0); }
        self.count_listened(now);
        let left = status.duration - status.position;
        if !state.preloaded.get() && !status.loading && (status.position > 2.0 || left < 20.0) {
            state.preloaded.set(true);
            let next = { let queue = self.queue.borrow(); let mut next = queue.upcoming(2); if next.is_empty() && queue.repeat == Repeat::All { next.extend(queue.items.first().map(|item| item.song.clone())); } next };
            let loader = self.loader.clone();
            self.prepare_video(next.first().cloned());
            std::thread::spawn(move || loader.preload(&next));
        }
        if status.ended { return self.ended(); }
        let crossfade = self.settings.borrow().float("crossfadeMs") / 1000.0;
        let effects_rate = self.effects().rate.max(0.5);
        if crossfade > 0.1 && status.duration > crossfade * 3.0 && !status.loading && left / effects_rate <= crossfade && !state.loop_on.get() && !state.stop_after.get() && self.may_crossfade() { return self.advance(true, crossfade); }
        self.lyrics_tick();
        self.bars_tick();
        self.show_position(false);
    }
    fn may_crossfade(&self) -> bool { if self.in_room() { return false; } let queue = self.queue.borrow(); queue.repeat != Repeat::One && (queue.repeat == Repeat::All || !queue.upcoming(1).is_empty()) }
    fn ended(self: &Rc<Self>) {
        if self.playback.stop_after.replace(false) {
            self.save_listened(true);
            self.engine.borrow_mut().pause();
            self.playback.playing.set(false);
            self.toast_tr("Riproduzione fermata a fine canzone");
            return self.seek_now(0.0);
        }
        if self.queue.borrow().repeat == Repeat::One { self.save_listened(true); self.engine.borrow_mut().seek(0.0); self.room_touched(true); return; }
        self.advance(true, 0.0);
    }
    fn failed(self: &Rc<Self>, error: &str) {
        let Some(song) = self.current() else { return };
        sonus::log!("[Player] {}: {error}", song.title);
        // A second attempt from the same point: links expire and connections drop
        if song.stream_target().is_some() && !self.playback.retried.replace(true) { return self.open(&song, self.playback.position.get(), true, 0.0); }
        if self.in_room() { self.engine.borrow_mut().unload(); return self.room_retry(&song.title); }
        self.playback.failures.set(self.playback.failures.get() + 1);
        if self.playback.failures.get() >= 3 || self.queue.borrow().upcoming(1).is_empty() {
            self.toast(&trf("Non riesco a riprodurre \"{}\"", &[&song.title]));
            self.playback.failures.set(0);
            self.engine.borrow_mut().unload();
            self.playback.playing.set(false);
            self.playback.waiting.set(true);
            return self.show_position(true);
        }
        self.toast(&trf("Non riesco a riprodurre \"{}\": passo alla prossima", &[&song.title]));
        self.advance(true, 0.0);
    }
    /// Minutes really heard, written every few seconds.
    fn count_listened(self: &Rc<Self>, now: Instant) {
        let state = &self.playback;
        state.heard.set(state.heard.get() + self.engine.borrow_mut().take_heard_ms());
        if state.heard_at.get().is_none_or(|last| now - last > Duration::from_secs(5)) { state.heard_at.set(Some(now)); self.save_listened(false); }
    }
    /// `finish`: another song follows. Songs heard for less than five seconds do not count.
    pub fn save_listened(self: &Rc<Self>, finish: bool) {
        let state = &self.playback;
        let heard = state.heard.get() + self.engine.borrow_mut().take_heard_ms();
        state.heard.set(heard);
        if let Some(song) = self.current().filter(|song| song.id > 0) && (state.listen.get().is_some() || heard >= 5000) && heard > 0 {
            if state.listen.get().is_none_or(|(_, listened)| listened != song.id) { let started = self.db.borrow_mut().start_listen(song.id); state.listen.set(self.checked(started).map(|listen| (listen, song.id))); }
            if let Some((listen, id)) = state.listen.get() { let saved = self.db.borrow().add_listened(listen, heard); self.checked(saved); self.rows.add_minutes(id, heard); }
            state.heard.set(0);
        }
        if finish { state.listen.set(None); state.heard.set(0); }
    }

    fn show_position(&self, now: bool) {
        let state = &self.playback;
        // Four times a second is as smooth as a progress bar needs
        if !now && state.shown.get().is_some_and(|shown| shown.elapsed() < Duration::from_millis(240)) { return; }
        state.shown.set(Some(Instant::now()));
        let (player, duration) = (self.ui.global::<Player>(), state.duration.get());
        let part = |seconds: f64| if duration > 0.0 { (seconds / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
        player.set_position(part(state.position.get()));
        if state.second.replace(state.position.get() as i64) != state.position.get() as i64 || now { player.set_time(clock(state.position.get()).into()); }
        player.set_playing(state.playing.get());
        player.set_loading(state.playing.get() && !state.waiting.get() && self.engine.borrow_mut().status().loading);
        if now {
            player.set_length(if duration > 0.0 { clock(duration).into() } else { "–:––".into() });
            player.set_length_seconds(duration as f32);
            let (from, to) = state.loop_range.get();
            player.set_loop_a(from.map_or(-1.0, part));
            player.set_loop_b(to.map_or(-1.0, part));
        } else if player.get_length_seconds() != duration as f32 { player.set_length(clock(duration).into()); player.set_length_seconds(duration as f32); }
    }
    pub fn song_shown(self: &Rc<Self>) {
        let (player, song) = (self.ui.global::<Player>(), self.current());
        player.set_has_song(song.is_some());
        let song = song.unwrap_or_default();
        player.set_title(song.title.as_str().into());
        player.set_artist(if song.artist.is_empty() && song.id > 0 { tr("Artista sconosciuto").into() } else { song.artist.as_str().into() });
        player.set_favorite(song.favorite);
        *self.playback.picture.borrow_mut() = song.cover.clone();
        player.set_picture(self.pictures.get(song.cover.as_deref(), 360));
        if self.playback.duration.get() <= 0.0 { self.playback.duration.set(song.duration); }
        self.rows.set_current((song.id > 0).then_some(song.id));
        self.stage_song();
        self.refresh_panel();
        self.show_position(true);
    }
    pub(super) fn player_picture_ready(&self, path: &str) { if self.playback.picture.borrow().as_deref() == Some(path) { self.ui.global::<Player>().set_picture(self.pictures.get(Some(path), 360)); } }
    pub fn queue_changed(self: &Rc<Self>) {
        let queue = self.queue.borrow();
        self.queue_rows.set(queue.items.iter().map(|item| Row { key: item.key as i64, song: item.song.clone() }).collect());
        self.queue_rows.set_current(queue.index.map(|index| queue.items[index].key as i64));
        let left: f64 = queue.items.iter().skip(queue.index.unwrap_or(0)).map(|item| item.song.duration).sum::<f64>() - self.playback.position.get();
        let shown = self.ui.global::<crate::Queue>();
        shown.set_current(queue.index.map_or(-1, |index| index as i32));
        shown.set_detail(if queue.items.is_empty() { "".into() } else { format!("{} · {}", super::text::songs(queue.items.len()), super::text::spoken((left.max(0.0) * 1000.0) as i64)).into() });
        drop(queue);
        self.room_touched(false);
        self.coming_shown();
    }

    pub(super) fn bind_player(self: &Rc<Self>) {
        let player = self.ui.global::<Player>();
        player.on_toggle(self.hook(|app| app.toggle()));
        player.on_next(self.hook(|app| app.next()));
        player.on_previous(self.hook(|app| app.previous()));
        player.on_seek(self.hook1(|app, part: f32| app.seek(part as f64 * app.playback.duration.get())));
        player.on_set_volume(self.hook1(|app, volume| app.set_volume(volume)));
        player.on_toggle_mute(self.hook(|app| app.toggle_mute()));
        player.on_toggle_shuffle(self.hook(|app| app.toggle_shuffle()));
        player.on_cycle_repeat(self.hook(|app| app.cycle_repeat()));
        player.on_toggle_favorite(self.hook(|app| app.toggle_favorite()));
        player.on_song_menu(self.hook2(|app, x, y| if let Some(song) = app.current() { app.song_menu(vec![Row { key: song.id, song }], None, x, y); }));
        let app = Rc::downgrade(self);
        player.on_time_at(move |part| app.upgrade().map(|app| clock(part.max(0.0) as f64 * app.playback.duration.get()).into()).unwrap_or_default());
        let queue = self.ui.global::<crate::Queue>();
        queue.on_play(self.hook1(|app, index: i32| app.jump(index as usize)));
        queue.on_remove(self.hook1(|app, index: i32| if app.may_control() { app.queue.borrow_mut().remove(index as usize); app.queue_changed(); }));
        queue.on_move(self.hook2(|app, from: i32, to: i32| if app.may_control() { app.queue.borrow_mut().move_item(from as usize, to as usize); app.queue_changed(); }));
        queue.on_clear(self.hook(|app| if app.may_control() { app.queue.borrow_mut().clear_upcoming(); app.queue_changed(); }));
        queue.on_menu(self.hook3(|app, index: i32, x, y| if let Some(row) = app.queue_rows.row(index as usize) { app.song_menu(vec![row], None, x, y); }));
        queue.on_save(self.hook(|app| { let ids = app.queue.borrow().items.iter().map(|item| item.song.id).filter(|id| *id > 0).collect(); app.new_playlist(ids); }));
    }
}

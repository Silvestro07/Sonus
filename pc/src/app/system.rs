//! Sonus and the rest of Windows: tray, mini player, media keys, dropped files, Discord, new versions.
use super::{App, on_ui, text::{tr, trf}};
use crate::{Dialog, MiniWindow, Player, Theme, Tray};
use slint::{ComponentHandle, Timer, winit_030::{EventResult, WinitWindowAccessor, winit}};
use sonus::{desktop::{self, MediaKey, MediaSession}, discord::{self, Presence}, release::{self, Release}};
use std::{cell::{Cell, RefCell}, path::PathBuf, rc::Rc, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};

#[derive(Default)]
pub struct State {
    tray: RefCell<Option<Tray>>, mini: RefCell<Option<MiniWindow>>, media: RefCell<Option<MediaSession>>, discord: RefCell<Option<(String, Presence)>>,
    told: RefCell<Option<(i64, String, bool)>>, activity: RefCell<Option<(i64, bool, f64, f64)>>, dropped: RefCell<Vec<PathBuf>>, drop_timer: Timer, stop_update: RefCell<Option<Arc<AtomicBool>>>, painted: Cell<Option<slint::Color>>,
}

impl App {
    /// The number of the main window for Windows, once it exists.
    fn window_number(&self) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        self.ui.window().with_winit_window(|window| match window.window_handle().ok()?.as_raw() { RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()), _ => None }).flatten()
    }
    pub(super) fn start_system(self: &Rc<Self>) {
        if self.window_number().is_none() { let app = Rc::downgrade(self); return Timer::single_shot(Duration::from_millis(50), move || if let Some(app) = app.upgrade() { app.start_system(); }); }
        self.make_tray();
        if let Some(window) = self.window_number() {
            match MediaSession::new(window, |key| on_ui(move |app| match key { MediaKey::Play => if !app.playback.playing.get() { app.toggle(); }, MediaKey::Pause => if app.playback.playing.get() { app.toggle(); }, MediaKey::Next => app.next(), MediaKey::Previous => app.previous() })) { Ok(session) => *self.system.media.borrow_mut() = Some(session), Err(error) => sonus::log!("[App] tasti multimediali: {error}") }
        }
        let app = Rc::downgrade(self);
        self.ui.window().on_winit_window_event(move |_, event| {
            use winit::event::WindowEvent;
            if let Some(app) = app.upgrade() { match event {
                WindowEvent::HoveredFile(_) => app.ui.set_dropping(true),
                WindowEvent::HoveredFileCancelled => app.ui.set_dropping(false),
                // Windows sends the files one by one: they are imported together
                WindowEvent::DroppedFile(path) => {
                    app.ui.set_dropping(false);
                    app.system.dropped.borrow_mut().push(path.clone());
                    let weak = Rc::downgrade(&app);
                    app.system.drop_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(120), move || if let Some(app) = weak.upgrade() { let paths = app.system.dropped.take(); app.import_paths(paths, (app.page() == "playlist").then(|| app.list.playlist.get())); });
                }
                _ => {}
            } }
            EventResult::Propagate
        });
        self.ui.global::<Player>().on_open_mini(self.hook(|app| app.open_mini()));
        self.ui.global::<Dialog>().on_skipped(self.hook(|app| { let accept = app.dialog_accept.borrow().clone(); let dialog = app.ui.global::<Dialog>(); dialog.set_option(true); app.close_dialog(); if let Some(accept) = accept { accept(app, &dialog); } }));
        self.apply_discord();
        self.paint_title_bar();
        self.system_tick();
        let app = Rc::downgrade(self);
        Timer::single_shot(Duration::from_secs(4), move || if let Some(app) = app.upgrade() { app.check_release(false); });
    }
    pub(super) fn make_tray(self: &Rc<Self>) {
        let tray = match Tray::new() { Ok(tray) => tray, Err(error) => return sonus::log!("[App] icona: {error}") };
        tray.on_show(self.hook(|app| app.show_window()));
        tray.on_toggle(self.hook(|app| app.toggle()));
        tray.on_next(self.hook(|app| app.next()));
        tray.on_previous(self.hook(|app| app.previous()));
        tray.on_mini(self.hook(|app| app.open_mini()));
        tray.on_leave(self.hook(|app| { if app.downloads.active() > 0 { app.show_window(); } app.close(); }));
        if let Err(error) = tray.show() { sonus::log!("[App] icona: {error}"); }
        *self.system.tray.borrow_mut() = Some(tray);
        *self.system.told.borrow_mut() = None;
    }
    pub fn show_window(self: &Rc<Self>) {
        self.close_mini();
        let _ = self.ui.show();
        self.ui.window().set_minimized(false);
        self.ui.window().with_winit_window(|window| window.focus_window());
        self.focus();
    }
    /// Another start of Sonus: `show`, or a link to a room.
    pub fn external(self: &Rc<Self>, message: &str) { self.show_window(); if message != "show" { sonus::log!("[App] link ricevuto"); self.open_code(message); } }
    pub(super) fn close_system(&self) {
        self.system.discord.borrow_mut().take();
        if let Some(media) = self.system.media.borrow_mut().take() { media.set_playing(None); }
        self.system.mini.borrow_mut().take();
        self.system.tray.borrow_mut().take();
    }

    // ---------- mini player ----------
    pub fn mini_open(&self) -> bool { self.system.mini.borrow().is_some() }
    pub fn open_mini(self: &Rc<Self>) {
        if self.mini_open() { return; }
        let mini = match MiniWindow::new() { Ok(mini) => mini, Err(error) => return self.toast(&error.to_string()) };
        mini.on_toggle(self.hook(|app| app.toggle()));
        mini.on_next(self.hook(|app| app.next()));
        mini.on_previous(self.hook(|app| app.previous()));
        mini.on_like(self.hook(|app| app.toggle_favorite()));
        mini.on_open(self.hook(|app| app.show_window()));
        mini.on_close(self.hook(|app| app.show_window()));
        mini.on_seek(self.hook1(|app, part: f32| app.seek(part as f64 * app.playback.duration.get())));
        mini.on_set_volume(self.hook1(|app, volume: f32| app.set_volume(volume)));
        mini.on_move(self.hook(|app| { let mini = app.system.mini.borrow(); if let Some(mini) = mini.as_ref() { mini.window().with_winit_window(|window| { let _ = window.drag_window(); }); } }));
        let app = Rc::downgrade(self);
        mini.window().on_close_requested(move || { if app.strong_count() > 0 { on_ui(|app| app.show_window()); } slint::CloseRequestResponse::KeepWindowShown });
        if let Some([x, y]) = self.settings.borrow().get("miniPlace").as_array().and_then(|place| <[i64; 2]>::try_from(place.iter().filter_map(|value| value.as_i64()).collect::<Vec<_>>()).ok()) { mini.window().set_position(slint::PhysicalPosition::new(x as i32, y as i32)); }
        if let Err(error) = mini.show() { return self.toast(&error.to_string()); }
        *self.system.mini.borrow_mut() = Some(mini);
        self.mini_shown();
        let _ = self.ui.hide();
    }
    fn close_mini(&self) {
        let Some(mini) = self.system.mini.borrow_mut().take() else { return };
        let place = mini.window().position();
        self.save_setting("miniPlace", vec![place.x, place.y]);
        let _ = mini.hide();
        // The window may be the one asking: it goes away after its own call has ended
        Timer::single_shot(Duration::ZERO, move || drop(mini));
    }
    fn mini_shown(&self) {
        let mini = self.system.mini.borrow();
        let Some(mini) = mini.as_ref() else { return };
        let (player, theme, own) = (self.ui.global::<Player>(), self.ui.global::<Theme>(), mini.global::<Theme>());
        mini.set_song(player.get_title()); mini.set_artist(player.get_artist()); mini.set_picture(player.get_picture()); mini.set_playing(player.get_playing()); mini.set_position(player.get_position()); mini.set_favorite(player.get_favorite()); mini.set_volume(player.get_volume());
        own.set_accent(theme.get_accent()); own.set_base(theme.get_base()); own.set_tint(theme.get_tint());
    }

    // ---------- what Windows and Discord show ----------
    pub fn paint_title_bar(&self) {
        let color = self.ui.global::<Theme>().get_base();
        if self.system.painted.get() == Some(color) { return; }
        if let Some(window) = self.window_number() { desktop::color_title_bar(window, color.red(), color.green(), color.blue()); self.system.painted.set(Some(color)); }
    }
    /// Four times a second; only real changes go out.
    pub(super) fn system_tick(self: &Rc<Self>) {
        self.mini_shown();
        self.paint_title_bar();
        let (song, playing) = (self.current().filter(|song| song.id != 0 || !song.title.is_empty()), self.playback.playing.get());
        let now = song.as_ref().map_or((0, String::new(), false), |song| (song.id, format!("{}\n{}\n{}", song.title, song.artist, song.cover.as_deref().unwrap_or_default()), playing));
        let old = self.system.told.replace(Some(now.clone()));
        if old.as_ref() != Some(&now) {
            if let Some(tray) = self.system.tray.borrow().as_ref() { tray.set_playing(playing); tray.set_about(song.as_ref().map_or("Sonus".into(), |song| format!("Sonus\n{}", song.title.chars().take(100).collect::<String>()).into())); }
            if let Some(media) = self.system.media.borrow().as_ref() { media.set_playing(song.as_ref().map(|_| playing)); }
            if old.is_none_or(|old| old.1 != now.1) && let Some(song) = song.clone() {
                // Reading the cover must not hold up the interface
                self.background(move || { let cover = song.cover.as_deref().and_then(|path| std::fs::read(path).ok()); (song, cover) }, |app, (song, cover)| if app.current().is_some_and(|now| now.id == song.id && now.title == song.title) && let Some(media) = app.system.media.borrow().as_ref() && let Err(error) = media.set_song(&song.title, &song.artist, &song.album, cover.as_deref()) { sonus::log!("[App] Windows: {error}"); });
            }
        }
        if let Some((_, presence)) = self.system.discord.borrow().as_ref() {
            let (position, duration, rate) = (self.playback.position.get(), self.playback.duration.get(), self.effects().rate.max(0.1));
            let now = sonus::db::now();
            let state = (song.as_ref().map_or(0, |song| song.id), playing, if playing { now - position / rate } else { 0.0 }, duration);
            let same = self.system.activity.borrow().is_some_and(|old| old.0 == state.0 && old.1 == state.1 && (old.2 - state.2).abs() < 2.5 && (old.3 - state.3).abs() < 1.0);
            if !same { *self.system.activity.borrow_mut() = Some(state); presence.show(song.map(|song| discord::activity(&song, position, duration, playing, rate, now))); }
        }
    }
    pub(super) fn apply_discord(&self) {
        let settings = self.settings.borrow();
        let id = Some(settings.text("discordClientId").trim()).filter(|id| !id.is_empty()).unwrap_or(discord::APP_ID).to_owned();
        let wanted = settings.bool("discordPresence") && !id.is_empty();
        let mut presence = self.system.discord.borrow_mut();
        if presence.as_ref().is_some_and(|(old, _)| !wanted || *old != id) { *presence = None; }
        if wanted && presence.is_none() { *presence = Some((id.clone(), Presence::new(id))); }
        *self.system.activity.borrow_mut() = None;
    }

    // ---------- new versions ----------
    pub(super) fn check_release(self: &Rc<Self>, asked: bool) {
        if !asked && !self.settings.borrow().bool("autoCheckUpdates") { return; }
        if asked { self.toast_tr("Controllo aggiornamenti..."); }
        self.background(release::check, move |app, found| match found {
            Ok(Some(new)) if asked || app.settings.borrow().text("skippedVersion") != new.version => app.offer_release(new),
            Ok(_) => if asked { app.toast(&trf("Hai già l'ultima versione ({})", &[sonus::config::VERSION])); },
            Err(error) => { sonus::log!("[Aggiornamenti] {error:#}"); if asked { app.toast(&trf("Controllo non riuscito: {}", &[&error.to_string()])); } }
        });
    }
    fn offer_release(self: &Rc<Self>, new: Release) {
        // A question that is already open is not covered
        if !self.ui.global::<Dialog>().get_kind().is_empty() { return; }
        let (title, notes) = (trf("È disponibile Sonus {}", &[&new.version]), new.notes.clone());
        self.open_dialog("update", &title, |dialog| { dialog.set_text(tr("L'app si chiude, si aggiorna e si riapre da sola. Playlist e canzoni restano.").into()); dialog.set_note(notes.into()); }, move |app, dialog| {
            if dialog.get_option() { return app.save_setting("skippedVersion", new.version.as_str()); }
            app.download_release(new.clone());
        });
    }
    fn download_release(self: &Rc<Self>, new: Release) {
        let stop = Arc::new(AtomicBool::new(false));
        *self.system.stop_update.borrow_mut() = Some(stop.clone());
        self.open_dialog("progress", &trf("Scarico Sonus {}...", &[&new.version]), |dialog| dialog.set_part(0.0), |_, _| {});
        let (folder, watched) = (self.paths.temp(), stop.clone());
        self.background(move || { let mut last = 0; release::download(&new, &folder, |part| { if part != last { last = part; let watched = watched.clone(); on_ui(move |app| { let dialog = app.ui.global::<Dialog>(); if dialog.get_kind() == "progress" { dialog.set_part(part as f32 / 100.0); } else { watched.store(true, Ordering::Relaxed); } }); } !watched.load(Ordering::Relaxed) }) }, move |app, setup| {
            if stop.load(Ordering::Relaxed) { return; }
            app.close_dialog();
            if let Some(setup) = app.checked(setup) { app.run_setup(setup); }
        });
    }
    pub(super) fn run_setup(self: &Rc<Self>, setup: PathBuf) { self.background(move || release::install(&setup), |app, done| if app.checked(done).is_some() { app.quit(); }); }

    pub(super) fn copy_diagnostics(self: &Rc<Self>) {
        let text = std::fs::read_to_string(self.paths.data.join("log.txt")).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let report = format!("Sonus {}\n{}\nplaying={} loading={}\n----- log -----\n{}", sonus::config::VERSION, self.room_report(), self.playback.playing.get(), self.ui.global::<Player>().get_loading(), lines[lines.len().saturating_sub(400)..].join("\n"));
        let done = desktop::copy_text(&report).map_err(anyhow::Error::from);
        if self.checked(done).is_some() { self.toast_tr("Diagnostica copiata"); }
    }
}
#[cfg(debug_assertions)]
impl App { pub fn mini_shot(&self, path: &str) { if let Some(mini) = self.system.mini.borrow().as_ref() { let shot = mini.window().take_snapshot().expect("snapshot"); image::save_buffer(path, shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).expect("save"); } } }

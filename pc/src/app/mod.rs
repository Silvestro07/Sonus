//! The running app: everything the interface shows and does goes through `App`, on the UI thread.
pub mod account; pub mod dialogs; pub mod home; pub mod lists; pub mod menu; pub mod nowplaying; pub mod pages; pub mod panel; pub mod pictures; pub mod playback; pub mod rooms; pub mod rows; pub mod shared; pub mod sound; pub mod studio; pub mod system; pub mod text; pub mod web;

use crate::{Dialog, MainWindow, Nav, Player, Popup};
use pictures::Pictures;
use rows::Rows;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode};
use sonus::{config::{Paths, Settings}, db::Database, downloads::{Downloads, Options}, engine::Engine, loader::Loader, queue::Queue, stream::Cache, youtube::{HelperPaths, YouTube}};
use std::{cell::{Cell, RefCell}, path::PathBuf, rc::Rc, sync::Arc, time::Duration};
use text::tr;

pub struct App {
    pub ui: MainWindow, pub paths: Paths, pub runtime: PathBuf,
    pub db: RefCell<Database>, pub settings: RefCell<Settings>,
    pub engine: RefCell<Engine>, pub queue: RefCell<Queue>, pub loader: Arc<Loader>, pub youtube: Arc<YouTube>, pub downloads: Downloads,
    pub pictures: Rc<Pictures>, pub rows: Rc<Rows>, pub queue_rows: Rc<Rows>,
    pub playback: playback::State, pub list: lists::State, pub home: home::State, pub panel: panel::State, pub sound: sound::State, pub pages: pages::State, pub stage_state: nowplaying::State, pub web_state: web::State, pub studio_state: studio::State, pub system: system::State, pub room: rooms::State, pub shared: shared::State, pub account: account::State, pub filling: Cell<bool>,
    menu_actions: RefCell<Vec<Option<menu::Action>>>, menu_place: Cell<(f32, f32)>, toast_timer: Timer,
    dialog_accept: RefCell<Option<dialogs::Accept>>, dialog_picture: RefCell<Option<Option<String>>>,
    history: RefCell<Vec<String>>, tick: Timer,
}

thread_local! { static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) }; }

/// Runs on the UI thread as soon as possible, from any thread. Nothing happens if the app is closing.
pub fn on_ui(work: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || { let app = APP.with(|app| app.borrow().clone()); if let Some(app) = app { work(&app); } });
}

impl App {
    /// Slow work goes to its own thread, its result comes back here.
    pub fn background<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&Rc<App>, T) + Send + 'static) {
        std::thread::spawn(move || { let result = work(); on_ui(move |app| done(app, result)); });
    }
    /// A callback without arguments for the interface, that does not keep the app alive.
    pub fn hook(self: &Rc<Self>, work: impl Fn(&Rc<App>) + 'static) -> impl Fn() + 'static { let app = Rc::downgrade(self); move || if let Some(app) = app.upgrade() { work(&app); } }
    pub fn hook1<A>(self: &Rc<Self>, work: impl Fn(&Rc<App>, A) + 'static) -> impl Fn(A) + 'static { let app = Rc::downgrade(self); move |a| if let Some(app) = app.upgrade() { work(&app, a); } }
    pub fn hook2<A, B>(self: &Rc<Self>, work: impl Fn(&Rc<App>, A, B) + 'static) -> impl Fn(A, B) + 'static { let app = Rc::downgrade(self); move |a, b| if let Some(app) = app.upgrade() { work(&app, a, b); } }
    pub fn hook3<A, B, C>(self: &Rc<Self>, work: impl Fn(&Rc<App>, A, B, C) + 'static) -> impl Fn(A, B, C) + 'static { let app = Rc::downgrade(self); move |a, b, c| if let Some(app) = app.upgrade() { work(&app, a, b, c); } }

    pub fn pick_file(&self, name: &str, extensions: &[&str], done: impl FnOnce(&Rc<App>, PathBuf) + Send + 'static) {
        let extensions: Vec<String> = extensions.iter().map(|text| (*text).to_owned()).collect();
        let name = tr(name);
        let window = self.ui.window().window_handle();
        let dialog = rfd::FileDialog::new().set_parent(&window).add_filter(name, &extensions);
        self.background(move || dialog.pick_file(), |app, path| if let Some(path) = path { done(app, path); });
    }
    pub fn focus(&self) { self.ui.invoke_take_focus(); }
    pub fn save_setting(&self, key: &str, value: impl Into<serde_json::Value>) { self.settings.borrow_mut().set(key, value); }
    /// Problems with the library are shown and written in the log, never ignored.
    pub fn checked<T>(self: &Rc<Self>, result: anyhow::Result<T>) -> Option<T> {
        match result { Ok(value) => Some(value), Err(error) => { sonus::log!("[App] {error:#}"); self.toast(&format!("{error:#}")); None } }
    }
    pub fn download_options(&self) -> Options { options(&self.paths, &self.settings.borrow(), &self.runtime) }

    pub fn go(self: &Rc<Self>, page: &str) {
        if page == "quick" { return self.open_quick(); }
        let nav = self.ui.global::<Nav>();
        let old = nav.get_page().to_string();
        if old != page || page == "playlist" || page == "artist" {
            let mut history = self.history.borrow_mut();
            history.push(if old == "playlist" { format!("playlist:{}", nav.get_playlist()) } else { old });
            if history.len() > 50 { history.remove(0); }
            nav.set_can_go_back(true);
        }
        self.show(page);
    }
    pub fn show(self: &Rc<Self>, page: &str) {
        let nav = self.ui.global::<Nav>();
        if page != "playlist" { nav.set_playlist(-1); }
        nav.set_page(page.into());
        self.refresh_page(true);
        self.refresh_video();
        self.focus();
    }
    pub fn back(self: &Rc<Self>) {
        if self.web_back() { return; }
        let Some(page) = self.history.borrow_mut().pop() else { return };
        self.ui.global::<Nav>().set_can_go_back(!self.history.borrow().is_empty());
        match page.strip_prefix("playlist:").and_then(|id| id.parse().ok()) { Some(id) => { self.list.playlist.set(id); self.show("playlist"); self.ui.global::<Nav>().set_playlist(id as i32); } None => self.show(&page) }
    }
    pub fn page(&self) -> String { self.ui.global::<Nav>().get_page().to_string() }
    /// `fresh`: the page was just opened, so filter and scroll position start again.
    pub fn refresh_page(self: &Rc<Self>, fresh: bool) {
        match self.page().as_str() {
            "home" => self.refresh_home(),
            "library" | "favorites" | "recent" | "playlist" | "artist" => self.refresh_list(fresh),
            "search" => { self.refresh_list(fresh); self.refresh_web(); }
            "web" => self.refresh_web(),
            "discover" => self.refresh_discover(false),
            "stats" => self.refresh_stats(),
            "downloads" => self.refresh_jobs(),
            "settings" => self.refresh_settings(),
            "rooms" => self.people_shown(),
            "account" => self.account_shown(),
            "equalizer" => self.equalizer_shown(),
            _ => {}
        }
    }
    fn picture_ready(&self, path: &str) {
        self.rows.picture_ready(path);
        self.queue_rows.picture_ready(path);
        self.home_picture_ready(path);
        self.lists_picture_ready(path);
        self.player_picture_ready(path);
        self.stage_picture_ready(path);
    }

    fn key(self: &Rc<Self>, key: &str, control: bool, shift: bool, alt: bool) -> bool {
        use slint::platform::Key;
        let is = |other: Key| key == slint::SharedString::from(other).as_str();
        if is(Key::Escape) {
            if self.ui.global::<Popup>().get_menu_open() { self.ui.global::<Popup>().set_menu_open(false); }
            else if !self.ui.global::<Dialog>().get_kind().is_empty() { self.close_dialog(); }
            else if self.studio_open() { return self.studio_key(key, control, shift); }
            else { return self.stage_escape(); }
            return true;
        }
        if !self.ui.global::<Dialog>().get_kind().is_empty() || self.stage_blocks_keys() { return false; }
        if self.studio_open() { self.studio_key(key, control, shift); return true; }
        if key == " " && self.voice_tap() { return true; }
        if is(Key::F11) { self.toggle_fullscreen(); return true; }
        if alt { if is(Key::LeftArrow) { self.back(); return true; } return false; }
        if is(Key::LeftArrow) || is(Key::RightArrow) {
            let forward = is(Key::RightArrow);
            if control { if forward { self.next() } else { self.previous() } } else if shift { self.seek_by(if forward { 5.0 } else { -5.0 }); } else if self.ui.global::<crate::Stage>().get_fullscreen() { self.seek_by(if forward { 5.0 } else { -5.0 }); } else { return false; }
            return true;
        }
        if control && (is(Key::UpArrow) || is(Key::DownArrow)) { self.set_volume((self.playback.volume.get() + if is(Key::UpArrow) { 0.05 } else { -0.05 }).clamp(0.0, 1.0)); return true; }
        let letter = key.to_lowercase();
        // Ctrl+letter arrives as a control character on some keyboards
        let letter = match letter.chars().next() { Some(control @ '\u{1}'..='\u{1a}') if control != '\t' && control != '\n' => ((control as u8 + b'a' - 1) as char).to_string(), _ => letter };
        match (control, letter.as_str()) {
            (true, "k") => self.open_quick(), (true, "f") => self.go("search"), (true, "l") => self.go("library"), (true, "n") => self.new_playlist(Vec::new()), (true, "i") => self.import_files(None),
            (true, "a") if self.is_list() => self.select_all(),
            (false, " ") => self.toggle(), (false, "m") => self.toggle_mute(), (false, "s") => self.toggle_shuffle(), (false, "r") => self.cycle_repeat(), (false, "l") => self.toggle_favorite(), (false, "q") => self.toggle_panel(Some(0)), (false, "e") => self.go("equalizer"), (false, "t") => if self.page() == "nowplaying" { self.back() } else { self.go("nowplaying") }, (false, "v") => self.cycle_backdrop(), (false, "f") if self.page() == "nowplaying" => self.toggle_fullscreen(), (false, "[") => self.set_point(false), (false, "]") => self.set_point(true),
            _ if is(Key::Delete) && self.is_list() => self.delete_songs(self.rows.chosen().into_iter().map(|row| row.song).collect()),
            _ if is(Key::Return) && self.is_list() => { let first = self.rows.selected.borrow().iter().min().copied(); if let Some(index) = first { self.play_row(index); } }
            _ => return false,
        }
        true
    }

    fn bind(self: &Rc<Self>) {
        let nav = self.ui.global::<Nav>();
        nav.on_go(self.hook1(|app, page: slint::SharedString| app.go(&page)));
        nav.on_back(self.hook(|app| app.back()));
        let popup = self.ui.global::<Popup>();
        popup.on_menu_chosen(self.hook1(|app, id: slint::SharedString| app.menu_chosen(&id)));
        let app = Rc::downgrade(self);
        self.ui.on_key(move |key, control, shift, alt| app.upgrade().is_some_and(|app| app.key(&key, control, shift, alt)));
        let app = Rc::downgrade(self);
        self.ui.window().on_close_requested(move || { if let Some(app) = app.upgrade() { app.close(); } slint::CloseRequestResponse::KeepWindowShown });
        self.bind_dialogs();
        self.bind_player();
        self.bind_lists();
        self.bind_home();
        self.bind_panel();
        self.bind_sound();
        self.bind_pages();
        self.bind_stage();
        self.bind_web();
        self.bind_studio();
        self.bind_room();
        self.bind_account();
        self.ui.global::<crate::Songs>().set_items(ModelRc::from(self.rows.clone()));
        self.ui.global::<crate::Queue>().set_items(ModelRc::from(self.queue_rows.clone()));
    }

    fn close(self: &Rc<Self>) {
        if self.downloads.active() > 0 { self.confirm(&tr("Chiudere Sonus?"), &tr("Ci sono download in corso: verranno interrotti."), &tr("Chiudi"), true, |app| app.quit()); } else { self.quit(); }
    }
    pub fn quit(self: &Rc<Self>) {
        self.tick.stop();
        self.save_listened(true);
        self.save_session();
        self.close_system();
        self.engine.borrow_mut().unload();
        let _ = self.youtube.save_links();
        let _ = self.ui.hide();
        self.last_sync();
        let connected = self.in_room();
        self.leave_room();
        // The goodbye has to reach the server before the program ends
        if self.stop_shared() || connected { std::thread::sleep(Duration::from_millis(350)); }
        let _ = slint::quit_event_loop();
    }
    pub fn save_session(&self) {
        let (queue, playback) = (self.queue.borrow(), &self.playback);
        let size = self.ui.window().size().to_logical(self.ui.window().scale_factor());
        let mut settings = self.settings.borrow_mut();
        settings.set("lastQueue", queue.items.iter().map(|item| item.song.id).filter(|id| *id > 0).take(2000).collect::<Vec<_>>());
        settings.set("lastSongId", queue.current().map(|song| song.id));
        settings.set("lastPosition", (playback.position.get() * 1000.0) as i64);
        settings.set("volume", (playback.volume.get() * 100.0).round() as i64);
        settings.set("muted", playback.muted.get());
        settings.set("repeatMode", queue.repeat.number());
        settings.set("shuffle", queue.shuffle);
        if !self.ui.window().is_maximized() && size.width > 300.0 { settings.set("windowSize", vec![size.width.round() as i64, size.height.round() as i64]); }
        settings.set("windowMaximized", self.ui.window().is_maximized());
        if let Err(error) = settings.save() { sonus::log!("[Impostazioni] {error:#}"); }
    }

    /// Main colours chosen by the user.
    pub fn apply_colors(&self) {
        let theme = self.ui.global::<crate::Theme>();
        let settings = self.settings.borrow();
        // A black main colour would hide buttons and bars: what is drawn never gets that dark
        if let Some(color) = color(settings.text("accent")) { let hsv = color.to_hsva(); theme.set_accent(if hsv.value < 0.5 { slint::Color::from_hsva(hsv.hue, hsv.saturation, 0.5, 1.0) } else { color }); }
        theme.set_background(settings.text("background").into());
        theme.set_strength(match settings.text("backgroundLight") { "high" => 1.0, "medium" => 0.65, _ => 0.35 });
        if let Some(color) = color(settings.text("glow")) { theme.set_glow(color); }
        if let Some(color) = color(settings.text("base")) { theme.set_base(color); }
        theme.set_motion(settings.bool("fxTransitions"));
        drop(settings);
        self.song_colors();
        self.ui.global::<crate::Stage>().set_bars(self.settings.borrow().bool("fxVisualizer"));
    }
}

pub fn color(text: &str) -> Option<slint::Color> { let number = u32::from_str_radix(text.strip_prefix('#')?, 16).ok()?; (text.len() == 7).then(|| slint::Color::from_argb_encoded(0xFF00_0000 | number)) }

fn options(paths: &Paths, settings: &Settings, runtime: &std::path::Path) -> Options {
    let music = settings.get("musicDir").as_str().filter(|text| !text.is_empty()).map_or_else(|| paths.music(), PathBuf::from);
    Options { music, temp: paths.temp(), covers: paths.covers(), ffmpeg: runtime.join("ffmpeg.exe"), audio_quality: settings.text("audioQuality").to_owned(), video_height: settings.text("videoQuality").parse().unwrap_or(720) }
}
/// ffmpeg, deno, Python and yt-dlp: next to the program, or `SONUS_RUNTIME` while developing.
fn runtime() -> PathBuf {
    std::env::var_os("SONUS_RUNTIME").map(PathBuf::from).unwrap_or_else(|| std::env::current_exe().ok().and_then(|path| path.parent().map(|folder| folder.join("runtime"))).unwrap_or_default())
}

pub fn run() -> anyhow::Result<()> {
    let paths = Paths::detect();
    let link = std::env::args().skip(1).find(|argument| !argument.starts_with("--"));
    if sonus::desktop::send_to_running(link.as_deref().unwrap_or("show")) { return Ok(()); }
    sonus::desktop::set_identity();
    let brought = std::env::var_os("SONUS_DATA_DIR").is_none().then(|| std::env::var_os("APPDATA")).flatten().map(|base| { let base = PathBuf::from(base); sonus::migration::import(&paths.data, &[base.join("SynthMusic"), base.join("KenMusic")]) });
    paths.create()?;
    sonus::log::open(&paths.data.join("log.txt"));
    sonus::log!("[App] Sonus {}", sonus::config::VERSION);
    match brought { Some(Ok(Some(old))) => sonus::log!("[App] libreria portata da {}", old.display()), Some(Err(error)) => sonus::log!("[App] vecchia libreria: {error:#}"), _ => {} }
    let db = Database::open(&paths)?;
    let settings = Settings::load(&paths.settings());
    let runtime = runtime();
    text::set_english(settings.text("language") == "en");
    if let Err(error) = sonus::updates::install_bundled(&runtime.join("engine"), &paths.data.join("engine")) { sonus::log!("[YouTube] {error:#}"); }
    let youtube = Arc::new(YouTube::new(HelperPaths { python: runtime.join("python/python.exe"), script: runtime.join("sonus_youtube.py"), engine: paths.data.join("engine"), deno: runtime.join("deno.exe"), cache: paths.data.join("engine_cache") }, paths.data.join("stream_cache.json")));
    { let youtube = youtube.clone(); std::thread::spawn(move || if let Err(error) = youtube.warm_up() { sonus::log!("[YouTube] {error:#}"); }); }
    let cache = Arc::new(Cache::new(paths.audio_cache())?);
    let loader = Arc::new(Loader::new(cache, youtube.clone(), runtime.join("ffmpeg.exe")));
    let downloads = Downloads::new(youtube.clone(), options(&paths, &settings, &runtime), |finished| on_ui(move |app| app.download_changed(finished)));
    let ui = MainWindow::new()?;
    text::set_english(settings.text("language") == "en");
    if let Some([width, height]) = settings.get("windowSize").as_array().and_then(|size| <[f64; 2]>::try_from(size.iter().filter_map(|value| value.as_f64()).collect::<Vec<_>>()).ok()) { ui.window().set_size(slint::LogicalSize::new(width as f32, height as f32)); }
    ui.window().set_maximized(settings.bool("windowMaximized"));
    let pictures = Rc::new(Pictures::new());
    let app = Rc::new(App {
        rows: Rows::new(pictures.clone(), false), queue_rows: Rows::new(pictures.clone(), true), pictures, ui, paths, runtime,
        db: RefCell::new(db), settings: RefCell::new(settings), engine: RefCell::new(Engine::new()), queue: RefCell::default(), loader, youtube, downloads,
        playback: Default::default(), list: Default::default(), home: Default::default(), panel: Default::default(), sound: Default::default(), pages: Default::default(), stage_state: Default::default(), web_state: Default::default(), studio_state: Default::default(), system: Default::default(), room: Default::default(), shared: Default::default(), account: Default::default(), filling: Default::default(),
        menu_actions: RefCell::default(), menu_place: Cell::default(), toast_timer: Timer::default(), dialog_accept: RefCell::default(), dialog_picture: RefCell::default(),
        history: RefCell::default(), tick: Timer::default(),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.bind();
    app.apply_colors();
    if app.settings.borrow().int("lyricsSearch") < 2 { let done = app.db.borrow().forget_missing_lyrics(); app.checked(done); app.save_setting("lyricsSearch", 2); }
    app.restore_session();
    app.refresh_playlists();
    app.refresh_page(true);
    let open = app.settings.borrow().bool("rightPanelVisible");
    app.ui.global::<Player>().set_panel_open(open);
    app.refresh_panel();
    { let weak = Rc::downgrade(&app); app.tick.start(TimerMode::Repeated, Duration::from_millis(40), move || if let Some(app) = weak.upgrade() { app.player_tick(); }); }
    app.trim_cache(app.settings.borrow().int("audioCacheMb") as u64);
    app.ui.show()?;
    app.focus();
    { let app = Rc::downgrade(&app); Timer::single_shot(Duration::from_millis(1500), move || if let Some(app) = app.upgrade() { app.start_shared(); }); }
    { let app = Rc::downgrade(&app); Timer::single_shot(Duration::ZERO, move || if let Some(app) = app.upgrade() { app.start_system(); }); }
    sonus::desktop::listen_for_others(|message| on_ui(move |app| app.external(&message)));
    if let Some(link) = link { let app = Rc::downgrade(&app); Timer::single_shot(Duration::from_millis(1200), move || if let Some(app) = app.upgrade() { app.external(&link); }); }
    #[cfg(debug_assertions)] debug_script(&app);
    slint::run_event_loop_until_quit()?;
    APP.with(|slot| slot.borrow_mut().take());
    // Helper threads may still be busy with the network: nothing they do matters any more
    std::process::exit(0);
}

/// Only in test builds: `SONUS_TEST_SCRIPT="2000 page library;500 shot C:/x.png;0 quit"` drives the app without touching mouse or keyboard.
#[cfg(debug_assertions)]
fn debug_script(app: &Rc<App>) {
    let Ok(script) = std::env::var("SONUS_TEST_SCRIPT") else { return };
    fn step(app: &Rc<App>, mut steps: std::collections::VecDeque<String>) {
        let Some(line) = steps.pop_front() else { return };
        let mut words = line.trim().splitn(3, ' ').map(str::to_owned);
        let (delay, action, value) = (words.next().unwrap_or_default().parse().unwrap_or(0), words.next().unwrap_or_default(), words.next().unwrap_or_default());
        let weak = Rc::downgrade(app);
        Timer::single_shot(Duration::from_millis(delay), move || {
            let Some(app) = weak.upgrade() else { return };
            let numbers: Vec<f32> = value.split(' ').filter_map(|text| text.parse().ok()).collect();
            let point = slint::LogicalPosition::new(numbers.first().copied().unwrap_or(0.0), numbers.get(1).copied().unwrap_or(0.0));
            use slint::platform::{PointerEventButton, WindowEvent};
            match action.as_str() {
                "page" => app.go(&value),
                "shot" => { let shot = app.ui.window().take_snapshot().expect("snapshot"); image::save_buffer(&value, shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).expect("save"); }
                "size" => app.ui.window().set_size(slint::LogicalSize::new(point.x, point.y)),
                "hover" => app.ui.window().dispatch_event(WindowEvent::PointerMoved { position: point }),
                "click" | "right" => {
                    let button = if action == "right" { PointerEventButton::Right } else { PointerEventButton::Left };
                    app.ui.window().dispatch_event(WindowEvent::PointerMoved { position: point });
                    app.ui.window().dispatch_event(WindowEvent::PointerPressed { position: point, button });
                    app.ui.window().dispatch_event(WindowEvent::PointerReleased { position: point, button });
                }
                "type" => for letter in value.chars() { let text: slint::SharedString = letter.into(); app.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() }); app.ui.window().dispatch_event(WindowEvent::KeyReleased { text }); },
                "state" => { let player = app.ui.global::<Player>(); eprintln!("STATE page={} song={} time={} playing={} loading={} rows={} queue={} toast={}", app.page(), player.get_title(), player.get_time(), player.get_playing(), player.get_loading(), slint::Model::row_count(&*app.rows), app.queue.borrow().items.len(), app.ui.global::<Popup>().get_toast()); }
                "cut" => { let song = app.db.borrow().all_songs().unwrap_or_default().into_iter().find(|song| song.stream_target().is_none()); if let Some(song) = song { app.open_cut(&song, None); } }
                "mix" => { let songs = app.db.borrow().all_songs().unwrap_or_default().into_iter().filter(|song| song.stream_target().is_none()).take(3).collect(); app.open_mix(songs); }
                "account" => { let ui = app.ui.global::<crate::AccountPage>(); let parts: Vec<&str> = value.split('|').collect(); match parts[..] { [mode, name, password] => { ui.set_mode(mode.parse().unwrap_or(0)); ui.invoke_submit(name.into(), password.into(), Default::default()); } _ => eprintln!("ACCOUNT {}", app.debug_account()) } }
                "room" => { let mut words = value.splitn(2, ' '); let (what, rest) = (words.next().unwrap_or_default(), words.next().unwrap_or_default()); let room = app.ui.global::<crate::Room>(); match what { "create" => room.invoke_create(rest.into()), "joinfile" => { let code = std::fs::read_to_string(rest).unwrap_or_default(); app.open_code(&code); } "codefile" => std::fs::write(rest, room.get_code().as_str()).expect("code"), "say" => room.invoke_say(rest.into()), "hostonly" => room.invoke_set_host_only(rest == "1"), "votedfirst" => room.invoke_set_voted_first(rest == "1"), "vote" => { use slint::Model; let key = room.get_coming().row_data(rest.parse().unwrap_or(0)).map(|item| item.key).unwrap_or_default(); room.invoke_vote(key); } "skip" => room.invoke_vote_skip(), "play" => { let songs: Vec<_> = app.db.borrow().all_songs().unwrap_or_default().into_iter().filter(|song| song.stream_target().is_none()).take(4).collect(); app.play_songs(songs, Some(0), Some(false)); } "toggle" => app.toggle(), "next" => app.next(), "sharefile" => { app.share_playlist(1); let shared = app.db.borrow().shared_playlists().unwrap_or_default(); std::fs::write(rest, &shared[0].1).expect("code"); } "shared" => for (id, _, _) in app.db.borrow().shared_playlists().unwrap_or_default() { let entries = app.db.borrow().entries(id).unwrap_or_default(); eprintln!("SHARED {} {} {:?}", app.playlist_name(id), entries.len(), entries.iter().map(|entry| entry.song.title.chars().take(9).collect::<String>()).collect::<Vec<_>>()); } "dropfirst" => { let shared = app.db.borrow().shared_playlists().unwrap_or_default(); let first = app.db.borrow().entries(shared[0].0).unwrap_or_default()[0].id; app.db.borrow_mut().remove_entries(&[first]).expect("remove"); app.db.borrow().edit_playlist(shared[0].0, "Rinominata da B", "", None).expect("rename"); } "suggest" => { let songs = app.db.borrow().all_songs().unwrap_or_default().into_iter().take(1).collect(); app.add_to_queue(songs); } "leave" => room.invoke_leave(), "tab" => room.set_tab(rest.parse().unwrap_or(0)), "share" => app.share_playlist(rest.parse().unwrap_or(1)), "voices" => { use slint::Model; let other = room.get_people().iter().find(|person| !person.me).map(|person| person.id).unwrap_or_default(); room.invoke_voices(other); } _ => eprintln!("ROOM {} {}", app.room_report(), app.debug_room()) } }
                "mini" => if app.mini_open() { app.show_window(); } else { app.open_mini(); },
                "minishot" => app.mini_shot(&value),
                "diagnostics" => app.copy_diagnostics(),
                "update" => app.check_release(true),
                "studio" => eprintln!("STUDIO {}", app.debug_studio()),
                "press" => { let key: slint::SharedString = if value == "space" { " ".into() } else { value.as_str().into() }; app.key(&key, false, false, false); }
                "drag" => { let point = |a: usize| slint::LogicalPosition::new(numbers.get(a).copied().unwrap_or(0.0), numbers.get(a + 1).copied().unwrap_or(0.0)); let window = app.ui.window(); let (from, to) = (point(0), point(2)); window.dispatch_event(WindowEvent::PointerMoved { position: from }); window.dispatch_event(WindowEvent::PointerPressed { position: from, button: PointerEventButton::Left }); for step in 1..=10 { let part = step as f32 / 10.0; window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(from.x + (to.x - from.x) * part, from.y + (to.y - from.y) * part) }); } window.dispatch_event(WindowEvent::PointerReleased { position: to, button: PointerEventButton::Left }); }
                "studiosave" => app.ui.global::<crate::Studio>().invoke_save(),
                "web" => eprintln!("WEB {}", app.debug_web()),
                "search" => app.search_for(&value),
                "import" => app.ui.global::<crate::Web>().invoke_import(),
                "tile" => app.ui.global::<crate::Web>().invoke_tile(point.x as i32, point.y as i32),
                "quick" => { app.open_quick(); app.ui.global::<crate::Quick>().set_query(value.as_str().into()); app.ui.global::<crate::Quick>().invoke_typed(); }
                "stage" => eprintln!("STAGE {}", app.debug_stage()),
                "mode" => app.set_stage_mode(point.x as i32),
                "full" => app.toggle_fullscreen(),
                "find" => if let Some(song) = app.current() { app.open_finder(&song, &value); },
                "escape" => { app.key(slint::SharedString::from(slint::platform::Key::Escape).as_str(), false, false, false); }
                "set" => { let (key, text) = value.split_once(" ").unwrap_or((&value, "")); app.save_setting(key, serde_json::from_str::<serde_json::Value>(text).unwrap_or_else(|_| text.into())); }
                "seek" => app.seek(point.x as f64),
                "stream" => { let mut parts = value.splitn(3, "|"); let (id, artist, title) = (parts.next().unwrap_or(""), parts.next().unwrap_or("Tests"), parts.next().unwrap_or("Stream")); let url = format!("https://www.youtube.com/watch?v={id}"); let path = format!("stream:{url}"); let _ = app.db.borrow().add_song(&sonus::db::NewSong { path: &path, title, artist, album: "", duration: 0.0, cover: None, source: "youtube", url: Some(&url), hidden: false }); let song = app.db.borrow().song_by_path(&path).ok().flatten(); if let Some(song) = song { app.play_songs(vec![song], Some(0), None); } }
                "quit" => { app.quit(); return; }
                other => eprintln!("unknown step {other}"),
            }
            step(&app, steps);
        });
    }
    step(app, script.split(';').map(str::to_owned).collect());
}

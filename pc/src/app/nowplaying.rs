//! "In riproduzione": lyrics, video, full screen, the video behind the interface and the colours of the song.
use super::{App, menu::{entry, icon, line}, text::{clock, tr}};
use crate::{Finder, FoundItem, Player, Stage};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use sonus::{db::Song, downloads::Task, lyrics::{self, Lyrics}, video::{Audio, Input, Video}, youtube::Found};
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, path::{Path, PathBuf}, rc::Rc, time::{Duration, Instant}};

const FIRST_PICTURE: Duration = Duration::from_secs(16);
const STUCK: Duration = Duration::from_secs(5);
/// A video nobody watches, or that stands still, gives its memory back. Its last picture stays.
const FORGET_HIDDEN: Duration = Duration::from_secs(45);
const FORGET_PAUSED: Duration = Duration::from_secs(120);
const ALONE_AFTER: u32 = 3000;

#[derive(Default)]
pub struct State {
    video: RefCell<Option<Video>>, source: RefCell<String>, turn: Cell<u64>, opened: Cell<Option<Instant>>, pictures: Cell<(u64, Option<Instant>)>, again: Cell<bool>, broken: RefCell<String>,
    still: Cell<Option<Instant>>, size: Cell<(u32, u32)>, area: Cell<(f32, f32)>, front: Cell<bool>, seen: Cell<bool>, next: RefCell<Option<Input>>, tint_at: Cell<Option<Instant>>,
    song: Cell<i64>, times: RefCell<Vec<i64>>, looking: RefCell<HashSet<i64>>, retries: RefCell<HashMap<i64, u32>>, cover: RefCell<Option<String>>, cover_tint: Cell<Option<Color>>, video_tint: Cell<Option<Color>>,
    results: RefCell<Vec<Lyrics>>, videos: RefCell<Vec<Found>>, target: RefCell<Option<Song>>, was_full: Cell<bool>,
}

/// The colour that catches the eye: strong colours count more than grey, black and white.
pub fn main_color(pixels: &[u8]) -> Option<Color> {
    let mut sums = [[0.0f32; 4]; 12];
    let step = (pixels.len() / 4 / 4000).max(1) * 4;
    for pixel in pixels.chunks_exact(4).step_by(step / 4) {
        let color = Color::from_rgb_u8(pixel[0], pixel[1], pixel[2]).to_hsva();
        let weight = color.saturation * color.saturation * color.value + 0.0005;
        let sum = &mut sums[(color.hue / 30.0) as usize % 12];
        for (total, value) in sum.iter_mut().zip([pixel[0], pixel[1], pixel[2]]) { *total += value as f32 * weight; }
        sum[3] += weight;
    }
    let best = sums.iter().max_by(|a, b| a[3].total_cmp(&b[3]))?;
    if best[3] <= 0.0 { return None; }
    let color = Color::from_rgb_u8((best[0] / best[3]) as u8, (best[1] / best[3]) as u8, (best[2] / best[3]) as u8).to_hsva();
    Some(Color::from_hsva(color.hue, (color.saturation * 1.15).min(0.85), color.value.clamp(0.62, 0.95), 1.0))
}
/// The cover, small and blurred, as a background, with its main colour.
fn soft(path: &str) -> Option<(SharedPixelBuffer<Rgba8Pixel>, Option<Color>)> {
    let small = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?.resize_to_fill(96, 64, image::imageops::FilterType::Triangle).to_rgba8();
    let color = main_color(small.as_raw());
    let blurred = image::imageops::blur(&small, 5.0);
    Some((SharedPixelBuffer::clone_from_slice(blurred.as_raw(), blurred.width(), blurred.height()), color))
}
pub fn web_picture(url: &str) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let picture = image::load_from_memory(&sonus::net::get_bytes(url, 4 << 20).ok()?).ok()?.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height()))
}

impl App {
    fn stage(&self) -> Stage<'_> { self.ui.global::<Stage>() }
    fn fresh(&self) -> Option<Song> { let id = self.current()?.id; self.db.borrow().song(id).ok().flatten().or_else(|| self.current()) }

    // ---------- which video ----------
    fn video_wanted(&self) -> bool { let stage = self.stage(); stage.get_backdrop_mode() > 0 || stage.get_fullscreen() || (stage.get_mode() > 0 && self.page() == "nowplaying") }
    /// A saved file first, then YouTube.
    fn video_source(&self, song: &Song) -> Option<String> {
        if let Some(path) = song.video_path.as_ref().filter(|path| Path::new(path).is_file()) { return Some(path.clone()); }
        let allowed = self.settings.borrow().bool("streamVideo") && (song.id <= 0 || self.db.borrow().video_auto(song.id).unwrap_or(true));
        song.video_url.clone().filter(|url| !url.is_empty()).or_else(|| song.stream_target().map(str::to_owned)).or_else(|| song.url.clone().filter(|url| !url.is_empty())).filter(|_| allowed)
    }
    fn video_height(&self) -> i64 { self.settings.borrow().text("videoQuality").parse().unwrap_or(720) }
    /// Opens, changes or closes the video so that it matches the song and what is on screen.
    pub fn refresh_video(self: &Rc<Self>) {
        let (state, stage) = (&self.stage_state, self.stage());
        let song = self.fresh();
        let source = song.as_ref().filter(|_| self.video_wanted()).and_then(|song| self.video_source(song));
        stage.set_backdrop(stage.get_backdrop_mode() > 0 && song.is_some());
        stage.set_can_search(song.is_some());
        let Some(source) = source else {
            self.close_video(true);
            stage.set_note(if song.is_some() { tr("Questa canzone non ha un video").into() } else { tr("Avvia una canzone").into() });
            return;
        };
        if *state.source.borrow() == source { return; }
        self.close_video(true);
        *state.source.borrow_mut() = source.clone();
        state.again.set(false);
        // Nothing to load while nothing plays: it starts together with the song
        if self.playback.playing.get() || Path::new(&source).is_file() { self.load_video(source); } else { stage.set_note(SharedString::default()); }
    }
    fn close_video(&self, forget: bool) {
        let (state, stage) = (&self.stage_state, self.stage());
        state.turn.set(state.turn.get() + 1);
        state.video.borrow_mut().take();
        state.opened.set(None);
        state.still.set(None);
        stage.set_loading(false);
        if forget { state.source.borrow_mut().clear(); state.broken.borrow_mut().clear(); state.video_tint.set(None); stage.set_has_video(false); stage.set_frame(Image::default()); }
    }
    fn load_video(self: &Rc<Self>, source: String) {
        let (state, stage) = (&self.stage_state, self.stage());
        let turn = state.turn.get() + 1;
        state.turn.set(turn);
        stage.set_loading(!stage.get_has_video());
        stage.set_note(tr("Carico il video...").into());
        let (loader, height) = (self.loader.clone(), self.video_height());
        self.background(move || if Path::new(&source).is_file() { Ok(Input::File(source.into())) } else { loader.video(&source, height, None) }, move |app, input| {
            if app.stage_state.turn.get() != turn { return; }
            match input { Ok(input) => app.open_video(input), Err(error) => app.video_failed(&format!("{error:#}")) }
        });
    }
    fn video_audio(&self) -> Audio {
        let watched = !self.ui.window().is_minimized() && (self.stage_state.seen.get() || !self.settings.borrow().bool("pauseVideoInBackground"));
        let playing = self.playback.playing.get() && !self.playback.waiting.get() && watched && !self.ui.global::<Player>().get_loading();
        Audio { position: self.playback.position.get(), rate: self.effects().rate, playing }
    }
    fn open_video(self: &Rc<Self>, input: Input) {
        let state = &self.stage_state;
        let fps = match self.settings.borrow().int("videoFps") { 0 => 30, fps => fps.clamp(5, 60) as u32 };
        self.fit_video();
        match Video::open(input, self.video_audio(), state.size.get(), fps, || super::on_ui(|app| app.video_picture())) {
            Ok(video) => { *state.video.borrow_mut() = Some(video); state.opened.set(Some(Instant::now())); state.pictures.set((0, None)); }
            Err(error) => self.video_failed(&format!("{error:#}")),
        }
    }
    fn video_failed(self: &Rc<Self>, error: &str) {
        let (state, stage) = (&self.stage_state, self.stage());
        let source = state.source.borrow().clone();
        sonus::log!("[Video] {error}");
        self.close_video(false);
        if !state.again.replace(true) && !source.is_empty() { return self.load_video(source); }
        *state.broken.borrow_mut() = source;
        stage.set_has_video(false);
        stage.set_note(tr("Il video non si apre: mostro la copertina").into());
    }
    /// A new picture is ready.
    fn video_picture(self: &Rc<Self>) {
        let (state, stage) = (&self.stage_state, self.stage());
        let video = state.video.borrow();
        let Some(video) = video.as_ref() else { return };
        let Some(frame) = video.take_frame() else { return };
        let first = state.pictures.replace((video.frame_count(), Some(Instant::now()))).1.is_none();
        if self.ui.window().is_minimized() { return video.recycle(frame); }
        if first || state.tint_at.get().is_none_or(|at| at.elapsed() > Duration::from_secs(2)) {
            state.tint_at.set(Some(Instant::now()));
            if self.settings.borrow().text("songColorSource") == "video" { state.video_tint.set(main_color(&frame.pixels)); self.song_colors(); }
        }
        stage.set_frame(Image::from_rgb8(rgb(&frame.pixels, frame.width, frame.height)));
        video.recycle(frame);
        if first { stage.set_has_video(true); stage.set_loading(false); stage.set_note(Default::default()); }
    }
    /// Pictures are made as big as the place that shows them, no bigger.
    fn fit_video(&self) {
        let (state, stage, window) = (&self.stage_state, self.stage(), self.ui.window());
        let (scale, full) = (window.scale_factor(), window.size());
        let size = if stage.get_fullscreen() || stage.get_hidden() { (full.width, full.height) }
            else if self.page() == "nowplaying" && stage.get_mode() > 0 { ((state.area.get().0 * scale) as u32, (state.area.get().1 * scale) as u32) }
            else { let part = (960.0 / full.width.max(1) as f32).min(1.0); ((full.width as f32 * part) as u32, (full.height as f32 * part) as u32) };
        let size = if size.0 < 16 || size.1 < 16 { (640, 360) } else { (size.0.min(1920), size.1.min(1080)) };
        if state.size.replace(size) != size && let Some(video) = &*state.video.borrow() { video.resize(size.0, size.1); }
    }
    /// The next song's video, so that it starts together with the song.
    pub fn prepare_video(self: &Rc<Self>, next: Option<Song>) {
        let source = next.filter(|_| self.video_wanted()).and_then(|song| self.video_source(&song)).filter(|source| !Path::new(source).is_file());
        let (Some(source), true) = (source, self.youtube.may_preload()) else { return };
        let (loader, height) = (self.loader.clone(), self.video_height());
        self.background(move || loader.video(&source, height, Some(3 << 20)).ok(), |app, input| *app.stage_state.next.borrow_mut() = input);
    }

    // ---------- four times a second ----------
    pub(super) fn stage_tick(self: &Rc<Self>) {
        let (state, stage) = (&self.stage_state, self.stage());
        let front = sonus::desktop::in_front();
        state.front.set(front);
        { let (window, place) = (self.ui.window().size(), self.ui.window().position()); state.seen.set(front || sonus::desktop::can_be_seen(place.x, place.y, window.width as i32, window.height as i32)); }
        let idle = sonus::desktop::idle_ms();
        if stage.get_fullscreen() { stage.set_controls(idle < 2500 || !front); }
        // The video alone, when the mouse rests
        let alone = stage.get_backdrop_mode() == 2 && stage.get_has_video() && self.playback.playing.get() && front && idle > ALONE_AFTER && !stage.get_fullscreen() && !self.busy();
        if alone != stage.get_hidden() { self.set_alone(alone); }
        self.fit_video();
        let audio = self.video_audio();
        let source = state.source.borrow().clone();
        if source.is_empty() { return; }
        let error = { let video = state.video.borrow(); let Some(video) = video.as_ref() else {
            // Not loaded yet, or unloaded while nobody looked
            drop(video);
            if audio.playing && *state.broken.borrow() != source && !stage.get_loading() && state.opened.get().is_none() { state.opened.set(Some(Instant::now())); self.load_video(source); }
            return;
        }; video.follow(audio); video.error() };
        if let Some(error) = error { return self.video_failed(&error); }
        let now = Instant::now();
        if !audio.playing {
            let since = state.still.get().unwrap_or(now);
            state.still.set(Some(since));
            state.opened.set(Some(now));
            if now - since > if self.playback.playing.get() { FORGET_HIDDEN } else { FORGET_PAUSED } { sonus::log!("[Video] fermo da un po': libero la memoria"); self.close_video(false); }
            return;
        }
        if state.still.take().is_some() { let count = state.pictures.get().0; state.pictures.set((count, state.pictures.get().1.map(|_| now))); }
        let stuck = match state.pictures.get().1 { None => state.opened.get().is_some_and(|opened| now - opened > FIRST_PICTURE), Some(last) => now - last > STUCK && !self.video_over() };
        if stuck { self.video_failed("il video si è bloccato"); }
    }
    /// Songs are often a little longer than their video.
    fn video_over(&self) -> bool { let (position, duration) = (self.playback.position.get(), self.playback.duration.get()); duration > 0.0 && duration - position < 15.0 }
    fn busy(&self) -> bool { self.ui.global::<crate::Popup>().get_menu_open() || !self.ui.global::<crate::Dialog>().get_kind().is_empty() || !self.ui.global::<Finder>().get_kind().is_empty() || self.ui.global::<crate::Picker>().get_open() }
    fn set_alone(&self, alone: bool) {
        self.stage().set_hidden(alone);
        let window = self.ui.window();
        if alone { self.stage_state.was_full.set(window.is_fullscreen()); window.set_fullscreen(true); } else if !self.stage_state.was_full.get() { window.set_fullscreen(false); }
        self.fit_video();
    }
    pub fn toggle_fullscreen(self: &Rc<Self>) {
        let stage = self.stage();
        let full = !stage.get_fullscreen();
        if stage.get_hidden() { self.set_alone(false); }
        stage.set_controls(true);
        stage.set_fullscreen(full);
        self.ui.window().set_fullscreen(full);
        self.refresh_video();
        self.fit_video();
        self.focus();
    }
    pub fn set_backdrop(self: &Rc<Self>, mode: i32) {
        let mode = mode.clamp(0, 2);
        self.stage().set_backdrop_mode(mode);
        self.save_setting("ambientMode", ["off", "background", "fullscreen"][mode as usize]);
        self.toast_tr(["Video di sfondo spento", "Il video della canzone fa da sfondo", "Il video resta da solo quando non tocchi il mouse"][mode as usize]);
        if mode != 2 && self.stage().get_hidden() { self.set_alone(false); }
        self.refresh_video();
    }
    pub fn cycle_backdrop(self: &Rc<Self>) { self.set_backdrop((self.stage().get_backdrop_mode() + 1) % 3); }
    pub fn set_stage_mode(self: &Rc<Self>, mode: i32) {
        self.stage().set_mode(mode);
        self.save_setting("nowPlayingMode", ["lyrics", "video", "both"][mode.clamp(0, 2) as usize]);
        self.refresh_video();
    }
    pub fn stage_escape(self: &Rc<Self>) -> bool {
        if !self.ui.global::<Finder>().get_kind().is_empty() { self.ui.global::<Finder>().set_kind(Default::default()); self.focus(); return true; }
        if self.stage().get_fullscreen() { self.toggle_fullscreen(); return true; }
        if self.stage().get_hidden() { self.set_alone(false); return true; }
        false
    }
    pub fn stage_blocks_keys(&self) -> bool { !self.ui.global::<Finder>().get_kind().is_empty() }

    // ---------- the song changed ----------
    pub fn stage_song(self: &Rc<Self>) {
        let (state, stage, song) = (&self.stage_state, self.stage(), self.fresh());
        stage.set_cover(self.pictures.get(song.as_ref().and_then(|song| song.cover.as_deref()), 800));
        let cover = song.as_ref().and_then(|song| song.cover.clone());
        if *state.cover.borrow() != cover {
            *state.cover.borrow_mut() = cover.clone();
            state.cover_tint.set(None);
            match cover {
                Some(path) => { let wanted = Some(path.clone()); self.background(move || soft(&path), move |app, look| if *app.stage_state.cover.borrow() == wanted { let (picture, tint) = look.map_or((Image::default(), None), |(buffer, tint)| (Image::from_rgba8(buffer), tint)); app.stage().set_soft_cover(picture); app.stage_state.cover_tint.set(tint); app.song_colors(); }); }
                None => { stage.set_soft_cover(Image::default()); self.song_colors(); }
            }
        }
        self.show_lyrics();
        self.refresh_video();
    }
    pub(super) fn stage_picture_ready(&self, path: &str) { if self.stage_state.cover.borrow().as_deref() == Some(path) { self.stage().set_cover(self.pictures.get(Some(path), 800)); } }
    /// The lights behind the glass take the colours of the song, if wanted.
    pub fn song_colors(&self) {
        let (theme, settings, state) = (self.ui.global::<crate::Theme>(), self.settings.borrow(), &self.stage_state);
        let chosen = match settings.text("songColorSource") { "custom" => super::color(settings.text("songColorCustom")), "video" => state.video_tint.get().or(state.cover_tint.get()), _ => state.cover_tint.get() };
        let accent = theme.get_accent();
        let two = settings.bool("backgroundTwo");
        let glow = if two { theme.get_glow() } else { accent };
        let lights = settings.text("background") == "song";
        match chosen.filter(|_| settings.bool("fxCoverColors")) {
            Some(color) => { let hsv = color.to_hsva(); theme.set_tint(color); theme.set_light_a(if lights { color } else { accent }); theme.set_light_b(if !lights { glow } else if two { Color::from_hsva((hsv.hue + 34.0) % 360.0, hsv.saturation * 0.9, hsv.value, 1.0).mix(&glow, 0.55) } else { color }); }
            None => { theme.set_tint(accent); theme.set_light_a(accent); theme.set_light_b(glow); }
        }
    }

    // ---------- lyrics ----------
    fn show_lyrics(self: &Rc<Self>) {
        let (state, stage) = (&self.stage_state, self.stage());
        let Some(song) = self.current().filter(|song| song.id > 0) else { stage.set_lines(Default::default()); state.times.borrow_mut().clear(); stage.set_timed(false); stage.set_lyrics_search(false); stage.set_lyrics_note(tr("Avvia una canzone").into()); return };
        state.song.set(song.id);
        let found = self.db.borrow().lyrics(song.id);
        let Some((words, checked, automatic, _)) = self.checked(found) else { return };
        let timed = lyrics::parse(&words.synced);
        let lines: Vec<SharedString> = if !timed.is_empty() { timed.iter().map(|line| line.1.as_str().into()).collect() } else if words.plain == "[Strumentale]" { vec![tr("Strumentale").into()] } else if words.plain.is_empty() { Vec::new() } else { words.plain.lines().map(Into::into).collect() };
        *state.times.borrow_mut() = timed.iter().map(|line| line.0).collect();
        stage.set_line(-1);
        stage.set_timed(!timed.is_empty());
        let same = stage.get_lines().iter().eq(lines.iter().cloned());
        if !same { stage.set_lines(ModelRc::new(VecModel::from(lines.clone()))); }
        self.lyrics_tick();
        if !lines.is_empty() { return; }
        let looking = state.looking.borrow().contains(&song.id);
        let later = state.retries.borrow().contains_key(&song.id);
        let automatic = automatic && self.settings.borrow().bool("autoLyrics");
        stage.set_lyrics_search(!looking && (checked || later || !automatic));
        stage.set_lyrics_note(if looking { tr("Cerco il testo...") } else if later { tr("Il servizio dei testi non risponde: riprovo da solo tra poco.") } else if !automatic { tr("Testo automatico spento.") } else if checked { tr("Non ho trovato il testo da solo.") } else { tr("Cerco il testo...") }.into());
        if !looking && !checked && automatic && !later { self.find_lyrics(&song, false); }
    }
    /// Called often: only moves the highlighted line.
    pub(super) fn lyrics_tick(&self) {
        let times = self.stage_state.times.borrow();
        if times.is_empty() { return; }
        let line = times.partition_point(|time| *time <= (self.playback.position.get() * 1000.0) as i64 + 150) as i32 - 1;
        let stage = self.stage();
        if stage.get_line() != line { stage.set_line(line); }
    }
    pub fn find_lyrics(self: &Rc<Self>, song: &Song, asked: bool) {
        let id = song.id;
        if id <= 0 || !self.stage_state.looking.borrow_mut().insert(id) { return; }
        let cut = self.db.borrow().lyrics(id).map(|found| found.3).unwrap_or_default();
        let text = |key: &str, other: &str| cut[key].as_str().filter(|text| !text.is_empty()).unwrap_or(other).to_owned();
        let (title, artist, album) = (text("sourceTitle", &song.title), text("sourceArtist", &song.artist), text("sourceAlbum", &song.album));
        let duration = cut["sourceDuration"].as_f64().unwrap_or(song.duration);
        let operations = cut["operations"].as_array().cloned().unwrap_or_default();
        let again = song.clone();
        self.background(move || lyrics::fetch(&title, &artist, &album, duration).map(|found| found.map(|found| lyrics::after_cuts(found, &operations))), move |app, found| {
            let state = &app.stage_state;
            state.looking.borrow_mut().remove(&id);
            match found {
                Ok(found) => { state.retries.borrow_mut().remove(&id); if asked && found.is_none() { app.toast_tr("Testo non trovato"); } let kept = app.db.borrow().lyrics(id).map(|old| old.0).unwrap_or_default(); let done = app.db.borrow().set_lyrics(id, &found.unwrap_or(kept)); app.checked(done); }
                Err(error) => {
                    sonus::log!("[Testi] {error:#}");
                    let turn = { let mut retries = state.retries.borrow_mut(); let turn = retries.entry(id).or_default(); *turn += 1; *turn };
                    if asked { app.toast_tr("Il servizio dei testi non risponde: riprovo da solo tra poco."); }
                    if turn <= 3 { let weak = Rc::downgrade(app); slint::Timer::single_shot(Duration::from_secs(90 * turn as u64), move || if let Some(app) = weak.upgrade() { app.find_lyrics(&again, asked); }); }
                }
            }
            if app.stage_state.song.get() == id { app.show_lyrics(); }
        });
        if self.stage_state.song.get() == id { self.show_lyrics(); }
    }
    fn use_lyrics(self: &Rc<Self>, song: &Song, words: Lyrics, adapt: bool) {
        let cut = self.db.borrow().lyrics(song.id).map(|found| found.3).unwrap_or_default();
        let words = if adapt { lyrics::after_cuts(words, cut["operations"].as_array().map(Vec::as_slice).unwrap_or_default()) } else { words };
        let done = self.db.borrow().set_lyrics(song.id, &words);
        self.checked(done);
        self.show_lyrics();
    }

    // ---------- looking by hand ----------
    pub fn open_finder(self: &Rc<Self>, song: &Song, kind: &str) {
        let finder = self.ui.global::<Finder>();
        *self.stage_state.target.borrow_mut() = Some(song.clone());
        self.finder_items(Vec::new());
        finder.set_query(if kind == "lyrics" { lyrics::default_query(&song.title, &song.artist) } else { format!("{} {}", song.artist, song.title).trim().to_owned() }.into());
        finder.set_kind(kind.into());
        self.finder_search();
    }
    fn finder_items(&self, items: Vec<FoundItem>) { let finder = self.ui.global::<Finder>(); finder.set_items(ModelRc::new(VecModel::from(items))); finder.set_chosen(-1); finder.set_preview(Default::default()); }
    fn finder_search(self: &Rc<Self>) {
        let finder = self.ui.global::<Finder>();
        let (kind, query) = (finder.get_kind().to_string(), finder.get_query().trim().to_owned());
        if query.is_empty() { return; }
        self.finder_items(Vec::new());
        finder.set_busy(true);
        finder.set_note(tr("Cerco...").into());
        let current = query.clone();
        let still = move |app: &App| { let finder = app.ui.global::<Finder>(); finder.get_query().trim() == current };
        let duration = self.stage_state.target.borrow().as_ref().map_or(0.0, |song| song.duration);
        let failed = |app: &Rc<App>, error: anyhow::Error| { sonus::log!("[Ricerca] {error:#}"); app.ui.global::<Finder>().set_note(tr("La ricerca non risponde: riprova tra poco").into()); };
        if kind == "lyrics" {
            self.background(move || lyrics::search(&query, duration), move |app, found| {
                if !still(app) { return; }
                let finder = app.ui.global::<Finder>();
                finder.set_busy(false);
                match found {
                    Ok(found) => {
                        finder.set_note(if found.is_empty() { tr("Nessun risultato") } else { String::new() }.into());
                        app.finder_items(found.iter().map(|item| FoundItem { title: item.title.as_str().into(), detail: [item.artist.as_str(), item.album.as_str()].into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join(" · ").into(), note: format!("{}{}", if item.lyrics.synced.is_empty() { String::new() } else { format!("{}  ", tr("A tempo")) }, clock(item.duration)).into(), picture: Default::default() }).collect());
                        *app.stage_state.results.borrow_mut() = found.into_iter().map(|item| item.lyrics).collect();
                    }
                    Err(error) => failed(app, error),
                }
            });
        } else {
            let youtube = self.youtube.clone();
            self.background(move || youtube.search(&query, 15), move |app, found| {
                if !still(app) { return; }
                let finder = app.ui.global::<Finder>();
                finder.set_busy(false);
                match found {
                    Ok(found) => {
                        finder.set_note(if found.entries.is_empty() { tr("Nessun risultato") } else { String::new() }.into());
                        app.finder_items(found.entries.iter().map(|item| FoundItem { title: item.title.as_str().into(), detail: item.channel.as_str().into(), note: clock(item.duration).into(), picture: Default::default() }).collect());
                        app.finder_pictures(&found.entries);
                    }
                    Err(error) => failed(app, error),
                }
            });
        }
    }
    pub fn finder_pictures(&self, found: &[Found]) {
        *self.stage_state.videos.borrow_mut() = found.to_vec();
        for (index, item) in found.iter().enumerate() {
            let (id, picture) = (item.id.clone(), item.id.clone());
            self.background(move || web_picture(&format!("https://i.ytimg.com/vi/{picture}/mqdefault.jpg")), move |app, buffer| {
                let items = app.ui.global::<Finder>().get_items();
                if app.stage_state.videos.borrow().get(index).is_some_and(|item| item.id == id) && let (Some(buffer), Some(mut item)) = (buffer, items.row_data(index)) { item.picture = Image::from_rgba8(buffer); items.set_row_data(index, item); }
            });
        }
    }
    fn finder_use(self: &Rc<Self>) {
        let finder = self.ui.global::<Finder>();
        let (kind, index) = (finder.get_kind().to_string(), finder.get_chosen());
        if kind == "match" { let found = self.stage_state.videos.borrow().get(index.max(0) as usize).filter(|_| index >= 0).cloned(); if let Some(found) = found { finder.set_kind(Default::default()); self.focus(); self.match_chosen(&found); } return; }
        let Some(song) = self.stage_state.target.borrow().clone() else { return };
        if kind != "write" && index < 0 { return; }
        finder.set_kind(Default::default());
        self.focus();
        match kind.as_str() {
            "write" => self.use_lyrics(&song, lyrics::typed(&finder.get_text()), false),
            "lyrics" => { let words = self.stage_state.results.borrow().get(index as usize).cloned(); if let Some(words) = words { self.use_lyrics(&song, words, true); } }
            _ => { let url = self.stage_state.videos.borrow().get(index as usize).map(|found| found.url.clone()); if let Some(url) = url { self.use_video(&song, None, Some(&url)); } }
        }
    }
    fn use_video(self: &Rc<Self>, song: &Song, path: Option<&Path>, url: Option<&str>) {
        let done = { let db = self.db.borrow(); db.set_video(song.id, path.map(|path| path.to_string_lossy().into_owned()).as_deref(), url).and_then(|()| db.set_video_auto(song.id, true)) };
        self.checked(done);
        self.stage_state.source.borrow_mut().clear();
        self.reload_song(song.id);
        self.refresh_video();
    }

    // ---------- menus ----------
    fn video_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(song) = self.fresh().filter(|song| song.id > 0) else { return };
        let file = song.video_path.clone().filter(|path| Path::new(path).is_file());
        let copy = song.clone(); let mut entries = vec![entry(icon!("search"), &tr("Cerca un altro video"), move |app| app.open_finder(&copy, "video"))];
        let copy = song.clone(); entries.push(entry(icon!("folder"), &tr("Scegli un file dal PC"), move |app| { let song = copy.clone(); app.pick_file("Video", &["mp4", "mkv", "webm", "mov", "avi", "m4v"], move |app, path| app.use_video(&song, Some(&path), None)); }));
        let original = song.stream_target().map(str::to_owned).or_else(|| song.url.clone());
        if song.video_url.is_some() && original.is_some() && song.video_url != original { let copy = song.clone(); entries.push(entry(icon!("refresh"), &tr("Torna al video originale"), move |app| app.use_video(&copy, None, None))); }
        if file.is_none() && let Some(url) = song.video_url.clone().or(original) { let copy = song.clone(); entries.push(entry(icon!("download"), &tr("Scarica il video sul PC"), move |app| { app.downloads.add(Task::Video { song: copy.id, url: url.clone(), name: format!("{} - {}", copy.artist, copy.title) }); app.toast_tr("Scarico il video..."); })); }
        if let Some(path) = file {
            entries.push(line());
            let shown = path.clone(); entries.push(entry(icon!("folder"), &tr("Mostra nella cartella"), move |_| super::lists::show_in_folder(&shown)));
            let copy = song.clone(); entries.push(entry(icon!("trash"), &tr("Togli il video"), move |app| {
                app.close_video(true);
                let (url, path) = (copy.video_url.clone(), PathBuf::from(&path));
                app.use_video(&copy, None, url.as_deref());
                // Only videos that Sonus downloaded go to the Recycle Bin, never the user's own files
                if path.starts_with(app.download_options().music) { app.background(move || trash::delete(&path).is_ok(), |app, gone| app.toast_tr(if gone { "Video nel Cestino" } else { "Il file del video è rimasto dov'era" })); }
            }).danger());
        }
        entries.push(line());
        let on = self.db.borrow().video_auto(song.id).unwrap_or(true);
        entries.push(entry(icon!("video"), &tr("Mostra il video di questa canzone"), move |app| { let done = app.db.borrow().set_video_auto(song.id, !on); app.checked(done); app.refresh_video(); }).checked(on));
        self.open_menu(&tr("VIDEO"), x, y, entries);
    }
    fn lyrics_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(song) = self.fresh().filter(|song| song.id > 0) else { return };
        let Some((words, _, automatic, _)) = self.checked(self.db.borrow().lyrics(song.id)) else { return };
        let copy = song.clone(); let mut entries = vec![entry(icon!("search"), &tr("Cerca un altro testo"), move |app| app.open_finder(&copy, "lyrics"))];
        let copy = song.clone(); entries.push(entry(icon!("refresh"), &tr("Cerca di nuovo da solo"), move |app| app.find_lyrics(&copy, true)));
        let copy = song.clone(); entries.push(entry(icon!("edit"), &tr("Scrivi o correggi"), move |app| app.write_lyrics(&copy)));
        if !words.plain.is_empty() {
            let (copy, plain) = (song.clone(), words.plain.clone());
            if !words.synced.is_empty() { let copy = copy.clone(); entries.push(entry(icon!("clock"), &tr("Togli i tempi"), move |app| app.use_lyrics(&copy, Lyrics { plain: plain.clone(), synced: String::new() }, false))); }
            entries.push(entry(icon!("trash"), &tr("Togli il testo"), move |app| app.use_lyrics(&copy, Lyrics::default(), false)).danger());
        }
        entries.push(line());
        entries.push(entry(icon!("lyrics"), &tr("Testo automatico per questa canzone"), move |app| { let done = app.db.borrow().set_lyrics_auto(song.id, !automatic); app.checked(done); app.show_lyrics(); }).checked(automatic));
        self.open_menu(&tr("TESTO"), x, y, entries);
    }
    fn write_lyrics(self: &Rc<Self>, song: &Song) {
        let finder = self.ui.global::<Finder>();
        let words = self.db.borrow().lyrics(song.id).map(|found| found.0).unwrap_or_default();
        *self.stage_state.target.borrow_mut() = Some(song.clone());
        finder.set_text(if words.synced.is_empty() { words.plain } else { words.synced }.into());
        finder.set_kind("write".into());
    }

    pub(super) fn bind_stage(self: &Rc<Self>) {
        let (stage, finder) = (self.stage(), self.ui.global::<Finder>());
        { let settings = self.settings.borrow();
            stage.set_mode(match settings.text("nowPlayingMode") { "video" => 1, "both" => 2, _ => 0 });
            stage.set_backdrop_mode(match settings.text("ambientMode") { "background" => 1, "fullscreen" => 2, "off" => 0, _ => 0 });
            stage.set_bars(settings.bool("fxVisualizer")); }
        stage.on_set_mode(self.hook1(|app, mode| app.set_stage_mode(mode)));
        stage.on_set_backdrop(self.hook1(|app, mode| app.set_backdrop(mode)));
        stage.on_seek_line(self.hook1(|app, line: i32| { let time = app.stage_state.times.borrow().get(line as usize).copied(); if let Some(time) = time { app.seek(time as f64 / 1000.0); app.lyrics_tick(); } }));
        stage.on_toggle_fullscreen(self.hook(|app| app.toggle_fullscreen()));
        stage.on_video_menu(self.hook2(|app, x, y| app.video_menu(x, y)));
        stage.on_lyrics_menu(self.hook2(|app, x, y| app.lyrics_menu(x, y)));
        stage.on_find_video(self.hook(|app| if let Some(song) = app.fresh() { app.open_finder(&song, "video"); }));
        stage.on_find_lyrics(self.hook(|app| if let Some(song) = app.fresh() { app.open_finder(&song, "lyrics"); }));
        stage.on_area(self.hook2(|app, width, height| app.stage_state.area.set((width, height))));
        stage.on_moved(self.hook(|app| { app.stage().set_controls(true); if app.stage().get_hidden() { app.set_alone(false); } }));
        finder.on_search(self.hook(|app| app.finder_search()));
        finder.on_choose(self.hook1(|app, index: i32| if let Some(words) = app.stage_state.results.borrow().get(index as usize) { app.ui.global::<Finder>().set_preview(words.plain.as_str().into()); }));
        finder.on_use(self.hook(|app| app.finder_use()));
        finder.on_close(self.hook(|app| { app.ui.global::<Finder>().set_kind(Default::default()); app.focus(); }));
        finder.on_write(self.hook(|app| { let song = app.stage_state.target.borrow().clone(); if let Some(song) = song { app.write_lyrics(&song); } }));
    }
    pub(super) fn bars_tick(&self) {
        if !self.stage().get_bars() || self.page() != "nowplaying" || self.stage().get_fullscreen() || !self.stage_state.seen.get() { return; }
        self.ui.global::<Player>().set_bands(ModelRc::new(VecModel::from(self.engine.borrow().spectrum().to_vec())));
    }
    pub fn debug_stage(&self) -> String {
        let (state, stage) = (&self.stage_state, self.stage());
        format!("video={} pictures={} ago={:?}ms size={:?} loading={} note={} lines={} line={} timed={} full={} lyrics_note={}", stage.get_has_video(), state.pictures.get().0, state.pictures.get().1.map(|at| at.elapsed().as_millis()), state.size.get(), stage.get_loading(), stage.get_note(), stage.get_lines().row_count(), stage.get_line(), stage.get_timed(), stage.get_fullscreen(), stage.get_lyrics_note())
    }
}
/// The last byte of each pixel is always 255: without it the graphics card gets a quarter less to copy.
fn rgb(pixels: &[u8], width: u32, height: u32) -> SharedPixelBuffer<slint::Rgb8Pixel> {
    let mut buffer = SharedPixelBuffer::new(width, height);
    for (to, from) in buffer.make_mut_slice().iter_mut().zip(pixels.chunks_exact(4)) { *to = slint::Rgb8Pixel { r: from[0], g: from[1], b: from[2] }; }
    buffer
}

//! Cutting a song and joining songs into a mix, on their waveforms.
use super::{App, panel::{exact, read_time, wave_image}, text::{tr, trf}};
use crate::{PickItem, PieceItem, Studio};
use slint::{Color, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use sonus::{db::{NewSong, Song}, engine::Engine, files::{self, Cut}, mixing::{Grab, Join, Mix, Piece}, source::open_file};
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, path::{Path, PathBuf}, rc::Rc, time::Duration};

const COLORS: [u32; 8] = [0xFF9B87F5, 0xFF4CC9F0, 0xFFFF8A5B, 0xFF5BE49B, 0xFFF15E8C, 0xFFE5C03A, 0xFF4C8DFF, 0xFFC06BFF];
const FORMATS: [&str; 4] = ["mp3", "wav", "flac", "m4a"];
const PREVIEW: i64 = 60_000;
#[derive(Default)]
pub struct State {
    song: RefCell<Option<(Song, PathBuf)>>, mix: RefCell<Mix>, waves: RefCell<HashMap<PathBuf, Rc<Vec<f32>>>>, pieces: Rc<VecModel<PieceItem>>, engine: RefCell<Option<Engine>>, timer: Timer,
    playing_from: Cell<i64>, playing_to: Cell<i64>, stop_at: Cell<Option<i64>>, serial: Cell<u64>, named: RefCell<String>, songs: RefCell<Vec<Song>>, picked: RefCell<Vec<i64>>, shown: RefCell<Vec<i64>>, previews: RefCell<HashMap<String, PathBuf>>, starts: RefCell<HashMap<u64, i64>>,
}

impl State { fn trimmed_same(&self, piece: &Piece) -> bool { self.starts.borrow().get(&piece.id) == Some(&piece.start) } }

impl App {
    fn studio(&self) -> Studio<'_> { self.ui.global::<Studio>() }
    pub fn studio_open(&self) -> bool { !self.studio().get_kind().is_empty() }
    fn mixing(&self) -> bool { self.studio().get_kind() == "mix" }

    // ---------- opening ----------
    /// Streamed songs are fetched first, then the work starts.
    fn with_files(self: &Rc<Self>, songs: Vec<Song>, work: impl FnOnce(&Rc<App>, Vec<(Song, PathBuf)>) + Send + 'static) {
        if songs.iter().any(|song| song.stream_target().is_some_and(|target| self.loader.cache.file(target).is_none())) { self.toast_tr("Preparo la canzone..."); }
        let loader = self.loader.clone();
        self.background(move || songs.into_iter().map(|song| { let file = loader.local_file(&song)?; anyhow::ensure!(file.is_file(), "File non trovato: {}", song.title); Ok((song, file)) }).collect::<anyhow::Result<Vec<_>>>(), move |app, files| if let Some(files) = app.checked(files) { work(app, files); });
    }
    pub fn open_cut(self: &Rc<Self>, song: &Song, part: Option<(f64, f64)>) {
        self.with_files(vec![song.clone()], move |app, mut files| {
            let Some((song, file)) = files.pop() else { return };
            app.pause();
            let studio = app.studio();
            let total = song.duration * 1000.0;
            app.studio_reset();
            studio.set_title(if song.artist.is_empty() { song.title.clone() } else { format!("{} · {}", song.title, song.artist) }.into());
            studio.set_name(trf("{} (taglio)", &[&song.title]).into());
            studio.set_total(total as f32);
            studio.set_kind("cut".into());
            *app.studio_state.song.borrow_mut() = Some((song, file.clone()));
            app.studio_view(0.0, total);
            let (from, to) = part.map_or((0.0, total), |(from, to)| (from * 1000.0, to * 1000.0));
            app.select_part(from, to);
            app.read_wave(file, 0);
            app.focus();
        });
    }
    pub fn open_mix(self: &Rc<Self>, songs: Vec<Song>) {
        self.with_files(songs, |app, files| {
            app.pause();
            app.studio_reset();
            app.studio().set_kind("mix".into());
            app.add_to_mix(files);
            app.focus();
        });
    }
    fn studio_reset(&self) {
        let (studio, state) = (self.studio(), &self.studio_state);
        state.serial.set(state.serial.get() + 1);
        *state.mix.borrow_mut() = Mix::default();
        state.waves.borrow_mut().clear();
        *state.song.borrow_mut() = None;
        *state.named.borrow_mut() = String::new();
        state.pieces.set_vec(Vec::new());
        studio.set_wave(Default::default()); studio.set_note(Default::default()); studio.set_busy(false); studio.set_cursor(0.0); studio.set_keep(0); studio.set_format(0); studio.set_replace(false); studio.set_picking(false); studio.set_guide(-1.0);
        studio.set_fade_in("0".into()); studio.set_fade_out("0".into()); studio.set_clock("0:00.000".into());
    }
    pub fn close_studio(&self) {
        self.stop_listening();
        *self.studio_state.engine.borrow_mut() = None;
        self.studio_reset();
        for (_, file) in self.studio_state.previews.borrow_mut().drain() { let _ = std::fs::remove_file(file); }
        self.studio().set_kind(Default::default());
        self.focus();
    }
    fn read_wave(self: &Rc<Self>, file: PathBuf, piece: u64) {
        let (ffmpeg, serial, path) = (self.loader.ffmpeg.clone(), self.studio_state.serial.get(), file.clone());
        self.background(move || files::waveform(&ffmpeg, &file, 6000), move |app, wave| {
            if app.studio_state.serial.get() != serial { return; }
            let Some((peaks, length)) = app.checked(wave) else { return };
            app.studio_state.waves.borrow_mut().insert(path, Rc::new(peaks));
            if piece > 0 { app.studio_state.mix.borrow_mut().measured(piece, (length * 1000.0) as i64); return app.mix_shown(); }
            let (studio, length) = (app.studio(), length * 1000.0);
            if length > 0.0 && (length - studio.get_total() as f64).abs() > 5.0 { let whole = studio.get_b() >= studio.get_total() - 5.0; studio.set_total(length as f32); app.studio_view(0.0, length); if whole { app.select_part(studio.get_a() as f64, length); } }
            app.cut_wave();
        });
    }

    // ---------- what is visible ----------
    fn studio_view(&self, from: f64, span: f64) {
        let studio = self.studio();
        let total = if self.mixing() { self.studio_state.mix.borrow().total().max(1000) as f64 * 1.04 } else { studio.get_total().max(1.0) as f64 };
        let span = span.clamp(50.0_f64.min(total), total.max(50.0));
        studio.set_span(span as f32);
        studio.set_from(from.clamp(0.0, (total - span).max(0.0)) as f32);
        if !self.mixing() { self.cut_wave(); }
    }
    fn cut_wave(&self) {
        let (studio, song) = (self.studio(), self.studio_state.song.borrow());
        let Some(peaks) = song.as_ref().and_then(|(_, file)| self.studio_state.waves.borrow().get(file).cloned()) else { return };
        let (total, from) = (studio.get_total().max(1.0) as f64, studio.get_from() as f64);
        studio.set_wave(wave_image(&peaks, from / total, (from + studio.get_span() as f64) / total, 1400, 300));
    }
    fn zoom(&self, turn: f32, at: f32) {
        let studio = self.studio();
        let (span, at) = (studio.get_span() as f64, at as f64);
        let point = studio.get_from() as f64 + span * at;
        let span = span * if turn > 0.0 { 0.8 } else { 1.25 };
        self.studio_view(point - span * at, span);
    }

    // ---------- the part to cut ----------
    fn select_part(&self, from: f64, to: f64) {
        let studio = self.studio();
        let total = studio.get_total() as f64;
        let (from, to) = (from.min(to).clamp(0.0, total), to.max(from).clamp(0.0, total));
        studio.set_a(from as f32); studio.set_b(to as f32);
        studio.set_start(exact(from / 1000.0).into()); studio.set_end(exact(to / 1000.0).into());
        studio.set_selection(trf("Selezione: {}", &[&exact((to - from) / 1000.0)]).into());
    }

    // ---------- the mix ----------
    fn joining(&self) -> (Join, i64) {
        let studio = self.studio();
        ([Join::Crossfade, Join::Overlap, Join::Cut, Join::Gap][studio.get_join().clamp(0, 3) as usize], (read_time(&studio.get_lasts()).unwrap_or(3.0).clamp(0.0, 60.0) * 1000.0) as i64)
    }
    fn add_to_mix(self: &Rc<Self>, files: Vec<(Song, PathBuf)>) {
        let (join, lasts) = self.joining();
        let known: HashSet<u64> = self.studio_state.mix.borrow().pieces.iter().map(|piece| piece.id).collect();
        self.studio_state.mix.borrow_mut().add(files, join, lasts);
        let new: Vec<(u64, PathBuf)> = self.studio_state.mix.borrow().pieces.iter().filter(|piece| !known.contains(&piece.id)).map(|piece| (piece.id, piece.path.clone())).collect();
        for (id, path) in new { self.read_wave(path, id); }
        self.mix_changed();
        self.studio_view(0.0, f64::MAX);
    }
    /// After an edit: the preview is not right any more.
    fn mix_changed(&self) { self.stop_listening(); self.mix_shown(); }
    fn mix_shown(&self) {
        let (studio, state) = (self.studio(), &self.studio_state);
        let mix = state.mix.borrow();
        let (lanes, count) = mix.lanes();
        let old: Vec<PieceItem> = state.pieces.iter().collect();
        let picture = |piece: &Piece| {
            let Some(peaks) = state.waves.borrow().get(&piece.path).cloned() else { return Default::default() };
            wave_image(&peaks, piece.start as f64 / piece.length as f64, piece.end as f64 / piece.length as f64, 900, 90)
        };
        let items: Vec<PieceItem> = mix.pieces.iter().zip(lanes).map(|(piece, lane)| {
            // While a piece only moves its picture stays the same one
            let same = old.iter().find(|item| item.id == piece.id as i32 && item.long == piece.len() as f32 && item.picture.size().width > 0 && state.trimmed_same(piece));
            PieceItem { id: piece.id as i32, title: piece.song.title.as_str().into(), tint: Color::from_argb_encoded(COLORS[piece.color % COLORS.len()]), at: piece.at as f32, long: piece.len() as f32, lane: lane as i32, picture: same.map_or_else(|| picture(piece), |item| item.picture.clone()), fade_in: piece.fade_in as f32, fade_out: piece.fade_out as f32, selected: Some(piece.id) == mix.selected }
        }).collect();
        *state.starts.borrow_mut() = mix.pieces.iter().map(|piece| (piece.id, piece.start)).collect();
        if old.len() == items.len() && old.iter().zip(&items).all(|(old, new)| old.id == new.id) { for (index, item) in items.into_iter().enumerate() { if old[index] != item { state.pieces.set_row_data(index, item); } } } else { state.pieces.set_vec(items); }
        studio.set_lanes(count as i32);
        studio.set_total(mix.total() as f32);
        studio.set_can_undo(mix.can_undo()); studio.set_can_redo(mix.can_redo());
        studio.set_chosen(mix.chosen().map(|piece| if piece.song.artist.is_empty() { piece.song.title.clone() } else { format!("{} · {}", piece.song.title, piece.song.artist) }).unwrap_or_default().into());
        if let Some(piece) = mix.chosen() {
            let time = |value: i64| slint::SharedString::from(exact(value as f64 / 1000.0));
            studio.set_start(time(piece.start)); studio.set_end(time(piece.end)); studio.set_at(time(piece.at)); studio.set_volume(format!("{}%", piece.volume).into());
            studio.set_fade_in(seconds(piece.fade_in).into()); studio.set_fade_out(seconds(piece.fade_out).into());
        }
        // The name follows the songs until the user writes one
        let name = mix.name();
        if studio.get_name().is_empty() || studio.get_name() == state.named.borrow().as_str() || state.named.borrow().is_empty() { studio.set_name(name.as_str().into()); *state.named.borrow_mut() = name; }
        drop(mix);
        self.cursor_shown(self.studio_state.mix.borrow().cursor as f64);
    }
    fn cursor_shown(&self, at: f64) {
        let studio = self.studio();
        studio.set_cursor(at as f32);
        studio.set_clock(format!("{} / {}", exact(at / 1000.0), super::text::clock(studio.get_total() as f64 / 1000.0)).into());
    }
    fn step(&self, id: &str, by: i64) {
        let studio = self.studio();
        if !self.mixing() {
            match id { "start" => self.select_part((studio.get_a() as f64 + by as f64 * 100.0).min(studio.get_b() as f64 - 10.0), studio.get_b() as f64), "end" => self.select_part(studio.get_a() as f64, (studio.get_b() as f64 + by as f64 * 100.0).max(studio.get_a() as f64 + 10.0)),
                "fade-in" => studio.set_fade_in(seconds(milliseconds(&studio.get_fade_in()) + by * 250).into()), _ => studio.set_fade_out(seconds(milliseconds(&studio.get_fade_out()) + by * 250).into()) }
            return;
        }
        let id = id.to_owned();
        self.studio_state.mix.borrow_mut().change(|piece| match id.as_str() { "start" => { piece.start = (piece.start + by * 100).max(0); } "end" => piece.end += by * 100, "at" => piece.at += by * 100, "fade-in" => piece.fade_in += by * 250, "fade-out" => piece.fade_out += by * 250, _ => piece.volume += by * 5 });
        self.mix_changed();
    }
    /// Something was typed and confirmed.
    fn apply_typed(self: &Rc<Self>, id: &str) {
        let studio = self.studio();
        let time = |text: slint::SharedString| read_time(&text).map(|value| (value * 1000.0).round() as i64);
        if !self.mixing() {
            match (id, time(studio.get_start()), time(studio.get_end())) { ("start" | "end", Some(from), Some(to)) if to > from => self.select_part(from as f64, to as f64), ("start" | "end", ..) => { self.select_part(studio.get_a() as f64, studio.get_b() as f64); self.toast_tr("Scrivi due tempi, per esempio 0:12.500"); } ("fade-in", ..) => studio.set_fade_in(seconds(milliseconds(&studio.get_fade_in())).into()), _ => studio.set_fade_out(seconds(milliseconds(&studio.get_fade_out())).into()) }
            return self.focus();
        }
        let value = match id { "start" => time(studio.get_start()), "end" => time(studio.get_end()), "at" => time(studio.get_at()), "fade-in" => Some(milliseconds(&studio.get_fade_in())), "fade-out" => Some(milliseconds(&studio.get_fade_out())), _ => studio.get_volume().trim().trim_end_matches('%').trim().parse().ok() };
        if let Some(value) = value { let id = id.to_owned(); self.studio_state.mix.borrow_mut().change(|piece| match id.as_str() { "start" => piece.start = value, "end" => piece.end = value, "at" => piece.at = value, "fade-in" => piece.fade_in = value, "fade-out" => piece.fade_out = value, _ => piece.volume = value }); }
        self.mix_changed();
        self.focus();
    }

    // ---------- listening ----------
    fn stop_listening(&self) {
        let state = &self.studio_state;
        state.serial.set(state.serial.get());
        state.timer.stop();
        if let Some(engine) = state.engine.borrow_mut().as_mut() { engine.unload(); }
        self.studio().set_playing(false);
    }
    fn listen_file(self: &Rc<Self>, file: PathBuf, at: f64, length: f64) {
        let ffmpeg = self.loader.ffmpeg.clone();
        let started = {
            let mut engine = self.studio_state.engine.borrow_mut();
            let engine = engine.get_or_insert_with(Engine::new);
            engine.set_volume(if self.playback.muted.get() { 0.0 } else { self.playback.volume.get() });
            engine.load(Box::new(move || open_file(&file, Some(&ffmpeg))), at, length, 0.0, true)
        };
        if self.checked(started).is_none() { return; }
        self.studio().set_playing(true);
        let app = Rc::downgrade(self);
        self.studio_state.timer.start(TimerMode::Repeated, Duration::from_millis(40), move || if let Some(app) = app.upgrade() { app.listen_tick(); });
    }
    fn listen_tick(self: &Rc<Self>) {
        let state = &self.studio_state;
        let Some(status) = state.engine.borrow_mut().as_mut().map(|engine| engine.status()) else { return };
        let at = state.playing_from.get() + (status.position * 1000.0) as i64;
        if !status.loading || status.position > 0.0 { if self.mixing() { state.mix.borrow_mut().cursor = at; } self.cursor_shown(at as f64); }
        if let Some(error) = status.error { self.stop_listening(); return self.toast(&error); }
        if state.stop_at.get().is_some_and(|end| at >= end) { return self.stop_listening(); }
        if status.ended {
            // The mix is heard one minute at a time: the next one follows by itself
            let next = state.playing_to.get();
            self.stop_listening();
            if self.mixing() && next < state.mix.borrow().total() - 50 { self.listen_mix(next); }
        }
    }
    fn listen(self: &Rc<Self>) {
        if self.studio().get_playing() { return self.stop_listening(); }
        if self.mixing() { let mix = self.studio_state.mix.borrow(); let at = if mix.cursor >= mix.total() - 100 { 0 } else { mix.cursor }; drop(mix); return self.listen_mix(at); }
        self.studio_state.stop_at.set(None);
        self.listen_cut(self.studio().get_cursor() as f64);
    }
    fn listen_cut(self: &Rc<Self>, at: f64) {
        let Some((_, file)) = self.studio_state.song.borrow().clone() else { return };
        let total = self.studio().get_total() as f64;
        self.studio_state.playing_from.set(0);
        self.listen_file(file, if at >= total - 50.0 { 0.0 } else { at / 1000.0 }, total / 1000.0);
    }
    fn listen_mix(self: &Rc<Self>, from: i64) {
        let state = &self.studio_state;
        let (clips, total) = { let mix = state.mix.borrow(); (mix.clips(), mix.total()) };
        if clips.is_empty() { return; }
        let to = (from + PREVIEW).min(total);
        let key = format!("{from} {clips:?}");
        state.stop_at.set(None);
        state.playing_from.set(from);
        state.playing_to.set(to);
        if let Some(file) = state.previews.borrow().get(&key).filter(|file| file.is_file()).cloned() { return self.listen_file(file, 0.0, (to - from) as f64 / 1000.0); }
        let serial = state.serial.get() + 1;
        state.serial.set(serial);
        self.studio().set_note(tr("Preparo l'anteprima...").into());
        let (ffmpeg, output) = (self.loader.ffmpeg.clone(), files::unique_path(&self.paths.temp(), &format!("mix {serial}"), "wav"));
        self.background(move || files::mix(&ffmpeg, &clips, &output, Some((from, to)), "192").map(|_| output), move |app, made| {
            let made = app.checked(made);
            app.studio().set_note(Default::default());
            let Some(file) = made else { return };
            app.studio_state.previews.borrow_mut().insert(key, file.clone());
            if app.studio_state.serial.get() == serial && app.mixing() { app.listen_file(file, 0.0, (to - from) as f64 / 1000.0); }
        });
    }
    fn studio_seek(self: &Rc<Self>, at: f64) {
        let at = at.clamp(0.0, self.studio().get_total() as f64);
        let playing = self.studio().get_playing();
        if self.mixing() { if playing { self.stop_listening(); } self.studio_state.mix.borrow_mut().cursor = at as i64; }
        else if playing { self.studio_state.stop_at.set(None); if let Some(engine) = self.studio_state.engine.borrow_mut().as_mut() { engine.seek(at / 1000.0); } }
        self.cursor_shown(at);
    }

    // ---------- saving ----------
    fn studio_save(self: &Rc<Self>) {
        if self.mixing() { return self.save_mix(); }
        let studio = self.studio();
        let (from, to, total, remove) = (studio.get_a() as i64, studio.get_b() as i64, studio.get_total() as i64, studio.get_keep() == 1);
        if !remove && to - from < 100 { return self.toast_tr("La selezione è troppo corta"); }
        if remove && from <= 5 && to >= total - 5 { return self.toast_tr("Non puoi eliminare tutta la canzone"); }
        if studio.get_replace() { self.confirm(&tr("Sostituire la canzone?"), &tr("Al suo posto resta la versione tagliata. Il file originale va nel Cestino."), &tr("Sostituisci"), true, |app| app.save_cut(true)); } else { self.save_cut(false); }
    }
    fn save_cut(self: &Rc<Self>, replace: bool) {
        let studio = self.studio();
        let Some((song, input)) = self.studio_state.song.borrow().clone() else { return };
        let cut = Cut { start_ms: studio.get_a() as i64, end_ms: studio.get_b() as i64, remove: studio.get_keep() == 1, fade_in_ms: milliseconds(&studio.get_fade_in()), fade_out_ms: milliseconds(&studio.get_fade_out()) };
        let options = self.download_options();
        let name = Some(studio.get_name().trim().to_owned()).filter(|name| !name.is_empty()).unwrap_or_else(|| trf("{} (taglio)", &[&song.title]));
        let stream = song.stream_target().is_some();
        let extension = if !replace { FORMATS[studio.get_format().clamp(0, 3) as usize].to_owned() } else if stream { "mp3".into() } else { input.extension().map_or("mp3".into(), |extension| extension.to_string_lossy().to_lowercase()) };
        let full = |title: &str| files::safe_name(&if song.artist.is_empty() { title.to_owned() } else { format!("{} - {title}", song.artist) }, "canzone");
        let output = if replace && !stream { files::unique_path(&options.temp, "taglio", &extension) } else { files::unique_path(&options.music, &full(if replace { &song.title } else { &name }), &extension) };
        self.stop_listening();
        studio.set_busy(true);
        studio.set_note(tr("Taglio in corso...").into());
        let (length, title, from) = (studio.get_total() as f64 / 1000.0, if replace { song.title.clone() } else { name.clone() }, song.clone());
        self.background(move || {
            let made = files::cut(&options.ffmpeg, &input, &output, cut, length, &options.audio_quality);
            if made.is_err() { let _ = std::fs::remove_file(&output); }
            made?;
            let _ = files::write_tags(&output, &title, &from.artist, &from.album, from.cover.as_deref().map(Path::new));
            anyhow::Ok(output)
        }, move |app, made| {
            app.studio().set_busy(false);
            app.studio().set_note(Default::default());
            let Some(output) = app.checked(made) else { return };
            let operation = serde_json::json!({ "mode": if cut.remove { "remove" } else { "keep" }, "startMs": cut.start_ms, "endMs": cut.end_ms });
            if replace { app.cut_replaces(&song, output, stream, operation); }
            else if let Some(id) = app.add_made_song(&output, &name, &song) { app.cut_lyrics(&song, id, operation); }
            app.close_studio();
        });
    }
    /// The words follow the cut, now or when they are looked for.
    fn cut_lyrics(self: &Rc<Self>, from: &Song, to: i64, operation: serde_json::Value) {
        let read = self.db.borrow().lyrics(from.id);
        let Some((lyrics, _, _, mut info)) = self.checked(read) else { return };
        if !info.is_object() { info = serde_json::json!({ "sourceTitle": from.title, "sourceArtist": from.artist, "sourceAlbum": from.album, "sourceDuration": from.duration, "operations": [] }); }
        if let Some(list) = info["operations"].as_array_mut() { list.push(operation.clone()); }
        let lyrics = (!lyrics.synced.is_empty()).then(|| sonus::lyrics::after_cuts(lyrics, &[operation]));
        let done = self.db.borrow().set_cut(to, &info, lyrics.as_ref());
        self.checked(done);
    }
    fn cut_replaces(self: &Rc<Self>, song: &Song, output: PathBuf, stream: bool, operation: serde_json::Value) {
        let current = self.current().is_some_and(|now| now.id == song.id);
        if current { self.engine.borrow_mut().unload(); }
        let path = if stream { output } else {
            let target = PathBuf::from(&song.path);
            let moved = trash::delete(&target).map_err(anyhow::Error::from).and_then(|_| Ok(std::fs::rename(&output, &target).or_else(|_| std::fs::copy(&output, &target).map(|_| { let _ = std::fs::remove_file(&output); }))?));
            if self.checked(moved).is_none() { return; }
            target
        };
        let duration = files::read_tags(&path, &self.paths.covers()).duration;
        let done = self.db.borrow().replace_file(song.id, &path.to_string_lossy(), duration);
        self.checked(done);
        self.cut_lyrics(song, song.id, operation);
        self.forget_wave(song.id);
        self.reload_song(song.id);
        if current { self.play_current(0.0, false, 0.0); }
        self.stage_song();
        self.refresh_page(false);
        self.toast_tr("Canzone aggiornata");
    }
    fn save_mix(self: &Rc<Self>) {
        let studio = self.studio();
        let (clips, songs, standard) = { let mix = self.studio_state.mix.borrow(); (mix.clips(), mix.songs(), mix.name()) };
        if clips.is_empty() { return self.toast_tr("Aggiungi prima una canzone"); }
        let options = self.download_options();
        let name = Some(studio.get_name().trim().to_owned()).filter(|name| !name.is_empty()).unwrap_or(standard);
        let output = files::unique_path(&options.music, &files::safe_name(&name, "Mix"), FORMATS[studio.get_format().clamp(0, 3) as usize]);
        let mut artists: Vec<String> = Vec::new();
        for song in &songs { if !song.artist.trim().is_empty() && !artists.contains(&song.artist) { artists.push(song.artist.clone()); } }
        artists.truncate(3);
        let (artist, cover) = (artists.join(", "), songs.iter().find_map(|song| song.cover.clone()));
        self.stop_listening();
        studio.set_busy(true);
        studio.set_note(tr("Creo il mix...").into());
        self.background(move || {
            let made = files::mix(&options.ffmpeg, &clips, &output, None, &options.audio_quality);
            if made.is_err() { let _ = std::fs::remove_file(&output); }
            made?;
            let _ = files::write_tags(&output, &name, &artist, "", cover.as_deref().map(Path::new));
            let duration = files::read_tags(&output, &options.covers).duration;
            anyhow::Ok((output, name, artist, cover, duration))
        }, |app, made| {
            app.studio().set_busy(false);
            app.studio().set_note(Default::default());
            let Some((path, name, artist, cover, duration)) = app.checked(made) else { return };
            let added = app.db.borrow().add_song(&NewSong { path: &path.to_string_lossy(), title: &name, artist: &artist, album: "", duration, cover: cover.as_deref(), source: "mix", url: None, hidden: false });
            app.checked(added);
            app.close_studio();
            app.refresh_page(false);
            app.toast(&trf("\"{}\" è nella libreria", &[&name]));
        });
    }

    // ---------- choosing songs ----------
    fn pick_songs(self: &Rc<Self>) {
        let songs = self.db.borrow().all_songs();
        *self.studio_state.songs.borrow_mut() = self.checked(songs).unwrap_or_default();
        self.studio_state.picked.borrow_mut().clear();
        self.studio().set_filter(Default::default());
        self.picks_shown();
        self.studio().set_picking(true);
    }
    fn picks_shown(&self) {
        let (studio, picked) = (self.studio(), self.studio_state.picked.borrow());
        let words: Vec<String> = studio.get_filter().to_lowercase().split_whitespace().map(str::to_owned).collect();
        let songs = self.studio_state.songs.borrow();
        let found: Vec<&Song> = songs.iter().filter(|song| { let text = format!("{} {} {}", song.title, song.artist, song.album).to_lowercase(); words.iter().all(|word| text.contains(word)) }).take(400).collect();
        *self.studio_state.shown.borrow_mut() = found.iter().map(|song| song.id).collect();
        studio.set_picked(picked.len() as i32);
        studio.set_songs(ModelRc::new(VecModel::from(found.into_iter().map(|song| PickItem { title: song.title.as_str().into(), detail: song.artist.as_str().into(), picture: self.pictures.get(song.cover.as_deref(), 96), on: picked.contains(&song.id) }).collect::<Vec<_>>())));
    }

    pub fn studio_key(self: &Rc<Self>, key: &str, control: bool, shift: bool) -> bool {
        use slint::platform::Key;
        let is = |other: Key| key == slint::SharedString::from(other).as_str();
        if is(Key::Escape) { if self.studio().get_picking() { self.studio().set_picking(false); } else { self.close_studio(); } return true; }
        if self.studio().get_picking() { return false; }
        let mix = self.mixing();
        match key.to_lowercase().as_str() {
            " " => self.listen(),
            "z" | "\u{1a}" if control && mix => { if shift { self.studio_state.mix.borrow_mut().redo(); } else { self.studio_state.mix.borrow_mut().undo(); } self.mix_changed(); }
            "y" | "\u{19}" if control && mix => { self.studio_state.mix.borrow_mut().redo(); self.mix_changed(); }
            _ if is(Key::Delete) && mix => { let (join, lasts) = self.joining(); self.studio_state.mix.borrow_mut().remove(join, lasts); self.mix_changed(); }
            _ => return false,
        }
        true
    }
    pub(super) fn bind_studio(self: &Rc<Self>) {
        let studio = self.studio();
        studio.set_pieces(ModelRc::from(self.studio_state.pieces.clone()));
        studio.on_close(self.hook(|app| app.close_studio()));
        studio.on_save(self.hook(|app| app.studio_save()));
        studio.on_toggle(self.hook(|app| app.listen()));
        studio.on_play_selection(self.hook(|app| { let (from, to) = (app.studio().get_a() as f64, app.studio().get_b() as i64); app.stop_listening(); app.studio_state.stop_at.set(Some(to)); app.listen_cut(from); }));
        studio.on_seek(self.hook1(|app, at: f32| { app.studio_seek(at as f64); app.focus(); }));
        studio.on_zoom(self.hook2(|app, turn: f32, at: f32| app.zoom(turn, at)));
        studio.on_scroll(self.hook1(|app, turn: f32| { let studio = app.studio(); let span = studio.get_span() as f64; app.studio_view(studio.get_from() as f64 - turn.signum() as f64 * span * 0.12, span); }));
        studio.on_fit(self.hook(|app| app.studio_view(0.0, f64::MAX)));
        studio.on_select(self.hook2(|app, from: f32, to: f32| app.select_part(from as f64, to as f64)));
        studio.on_edge(self.hook1(|app, end: bool| { let studio = app.studio(); let (at, a, b) = (studio.get_cursor() as f64, studio.get_a() as f64, studio.get_b() as f64); if end { app.select_part(a.min(at - 10.0), at); } else { app.select_part(at, b.max(at + 10.0)); } }));
        studio.on_step(self.hook2(|app, id: slint::SharedString, by: i32| app.step(&id, by as i64)));
        studio.on_apply(self.hook1(|app, id: slint::SharedString| app.apply_typed(&id)));
        studio.on_grab(self.hook2(|app, id: i32, part: i32| { app.studio_state.mix.borrow_mut().grab(id as u64, [Grab::Move, Grab::Start, Grab::End, Grab::FadeIn, Grab::FadeOut][part.clamp(0, 4) as usize]); app.mix_shown(); app.focus(); }));
        let app = Rc::downgrade(self);
        studio.on_drag(move |by, shift, alt| if let Some(app) = app.upgrade() {
            // Edges stick within about 8 pixels of a 1100-pixel timeline
            let snap = if app.studio().get_snap() && !alt { (app.studio().get_span() / 140.0) as i64 } else { 0 };
            let stuck = app.studio_state.mix.borrow_mut().drag(by as i64, snap, shift);
            app.studio().set_guide(stuck.map_or(-1.0, |at| at as f32));
            app.mix_changed();
        });
        studio.on_drop(self.hook(|app| { app.studio_state.mix.borrow_mut().drop(); app.studio().set_guide(-1.0); app.mix_shown(); }));
        studio.on_add(self.hook(|app| app.pick_songs()));
        studio.on_split(self.hook(|app| { let done = app.studio_state.mix.borrow_mut().split(); if done { app.mix_changed(); } else { app.toast_tr("Metti il cursore dentro la canzone scelta"); } }));
        studio.on_remove(self.hook(|app| { let (join, lasts) = app.joining(); app.studio_state.mix.borrow_mut().remove(join, lasts); app.mix_changed(); }));
        studio.on_undo(self.hook(|app| { app.studio_state.mix.borrow_mut().undo(); app.mix_changed(); }));
        studio.on_redo(self.hook(|app| { app.studio_state.mix.borrow_mut().redo(); app.mix_changed(); }));
        studio.on_join_one(self.hook(|app| { let (join, lasts) = app.joining(); let done = app.studio_state.mix.borrow_mut().join_selected(join, lasts); if done { app.mix_changed(); } else { app.toast_tr("Scegli una canzone che ne ha un'altra prima"); } }));
        studio.on_join_all(self.hook(|app| { let (join, lasts) = app.joining(); app.studio_state.mix.borrow_mut().join_all(join, lasts); app.mix_changed(); app.studio_view(0.0, f64::MAX); }));
        studio.on_filter_changed(self.hook(|app| app.picks_shown()));
        studio.on_pick(self.hook1(|app, index: i32| { let id = app.studio_state.shown.borrow().get(index as usize).copied(); if let Some(id) = id { { let mut picked = app.studio_state.picked.borrow_mut(); if let Some(place) = picked.iter().position(|other| *other == id) { picked.remove(place); } else { picked.push(id); } } app.picks_shown(); } }));
        studio.on_pick_done(self.hook1(|app, add: bool| {
            app.studio().set_picking(false);
            app.focus();
            if !add { return; }
            let chosen: Vec<Song> = { let songs = app.studio_state.songs.borrow(); app.studio_state.picked.borrow().iter().filter_map(|id| songs.iter().find(|song| song.id == *id).cloned()).collect() };
            app.with_files(chosen, |app, files| if app.mixing() { app.add_to_mix(files); });
        }));
    }
    pub fn debug_studio(&self) -> String { let (studio, mix) = (self.studio(), self.studio_state.mix.borrow()); format!("kind={} a={:.0} b={:.0} total={:.0} cursor={:.0} playing={} busy={} note={} wave={} pieces={:?}", studio.get_kind(), studio.get_a(), studio.get_b(), studio.get_total(), studio.get_cursor(), studio.get_playing(), studio.get_busy(), studio.get_note(), studio.get_wave().size().width, mix.pieces.iter().map(|piece| (piece.start, piece.end, piece.at, piece.fade_in, piece.fade_out)).collect::<Vec<_>>()) }
}
fn milliseconds(text: &str) -> i64 { (text.trim().trim_end_matches('s').trim().replace(',', ".").parse::<f64>().unwrap_or(0.0).clamp(0.0, 60.0) * 1000.0).round() as i64 }
fn seconds(milliseconds: i64) -> String { format!("{} s", milliseconds.clamp(0, 60_000) as f64 / 1000.0) }

//! The side panel: queue, and loops A-B on the waveform.
use super::{App, menu::{entry, icon, line}, text::{tr, trf}};
use crate::{LoopItem, Panel, Player};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use sonus::db::Song;
use std::{cell::{Cell, RefCell}, collections::VecDeque, rc::Rc};

#[derive(Default)]
pub struct State { waves: RefCell<VecDeque<(i64, Rc<Vec<f32>>)>>, shown: Cell<i64>, asked: Cell<i64>, active: Cell<Option<i64>> }

/// White bars on nothing, so the interface can give them any colour. `from`..`to` is the visible part, 0..1.
pub fn wave_image(peaks: &[f32], from: f64, to: f64, width: u32, height: u32) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let bars = (width / 4).max(1);
    let pixels = buffer.make_mut_slice();
    for bar in 0..bars {
        let at = |part: f64| (((from + (to - from) * part) * peaks.len() as f64) as usize).min(peaks.len());
        let (first, last) = (at(bar as f64 / bars as f64), at((bar + 1) as f64 / bars as f64));
        let peak = peaks[first.min(peaks.len().saturating_sub(1))..last.max(first + 1).min(peaks.len())].iter().copied().fold(0.0f32, f32::max);
        let half = ((peak * (height as f32 / 2.0 - 2.0)) as u32).max(1);
        for y in height / 2 - half..height / 2 + half { for x in 0..3 { if let Some(pixel) = pixels.get_mut((y * width + bar * 4 + x) as usize) { *pixel = Rgba8Pixel { r: 255, g: 255, b: 255, a: 255 }; } } }
    }
    Image::from_rgba8(buffer)
}
/// "1:02.345", "62.3" or "62"
pub fn read_time(text: &str) -> Option<f64> {
    let mut seconds = 0.0;
    for part in text.trim().replace(',', ".").split(':') { let number: f64 = part.trim().parse().ok()?; if number < 0.0 { return None; } seconds = seconds * 60.0 + number; }
    Some(seconds)
}
pub fn exact(seconds: f64) -> String { let milliseconds = (seconds.max(0.0) * 1000.0).round() as i64; format!("{}:{:02}.{:03}", milliseconds / 60000, milliseconds / 1000 % 60, milliseconds % 1000) }

impl App {
    pub fn toggle_panel(self: &Rc<Self>, tab: Option<i32>) {
        let (player, panel) = (self.ui.global::<Player>(), self.ui.global::<Panel>());
        let open = match tab { Some(tab) => { let other = panel.get_tab() != tab || !player.get_panel_open(); panel.set_tab(tab); other } None => !player.get_panel_open() };
        player.set_panel_open(open);
        self.save_setting("rightPanelVisible", open);
        self.refresh_panel();
    }
    /// Waveform and saved loops of the current song. Only worked out while the panel is open.
    pub fn refresh_panel(self: &Rc<Self>) {
        let (panel, song) = (self.ui.global::<Panel>(), self.current());
        let id = song.as_ref().map_or(0, |song| song.id);
        if !self.ui.global::<Player>().get_panel_open() { return; }
        if self.panel.shown.replace(id) != id { self.panel.active.set(None); panel.set_wave(Default::default()); }
        let loops = self.db.borrow().loops(id);
        let loops = self.checked(loops).unwrap_or_default();
        panel.set_loops(ModelRc::new(VecModel::from(loops.iter().map(|item| LoopItem { id: item.id as i32, name: item.name.as_str().into(), detail: format!("{} – {}", super::text::clock(item.start_ms as f64 / 1000.0), super::text::clock(item.end_ms as f64 / 1000.0)).into(), active: self.playback.loop_on.get() && self.panel.active.get() == Some(item.id) }).collect::<Vec<_>>())));
        let (from, to) = self.playback.loop_range.get();
        panel.set_from(from.map(exact).unwrap_or_default().into());
        panel.set_to(to.map(exact).unwrap_or_default().into());
        panel.set_loop_on(self.playback.loop_on.get());
        let Some(song) = song.filter(|song| song.id > 0) else { panel.set_wave_note(tr("Nessuna canzone").into()); return };
        if panel.get_wave().size().width == 0 { self.load_wave(&song); }
    }
    fn load_wave(self: &Rc<Self>, song: &Song) {
        let panel = self.ui.global::<Panel>();
        if let Some((_, peaks)) = self.panel.waves.borrow().iter().find(|(id, _)| *id == song.id) { panel.set_wave(wave_image(peaks, 0.0, 1.0, 900, 180)); return; }
        let ready = song.stream_target().is_none_or(|target| self.loader.cache.file(target).is_some());
        if !ready { panel.set_wave_note(tr("La forma d'onda arriva tra poco").into()); return; }
        if self.panel.asked.replace(song.id) == song.id { return; }
        panel.set_wave_note(tr("Preparo la forma d'onda...").into());
        let (loader, song) = (self.loader.clone(), song.clone());
        self.background(move || (song.id, loader.local_file(&song).and_then(|path| sonus::files::waveform(&loader.ffmpeg, &path, 1200))), |app, (id, wave)| {
            app.panel.asked.set(0);
            match wave {
                Ok((peaks, _)) => { let mut waves = app.panel.waves.borrow_mut(); waves.push_front((id, Rc::new(peaks))); waves.truncate(20); drop(waves); app.refresh_panel(); }
                Err(error) => { sonus::log!("[Forma d'onda] {error:#}"); app.ui.global::<Panel>().set_wave_note(tr("Forma d'onda non disponibile").into()); }
            }
        });
    }
    pub fn forget_wave(&self, id: i64) { self.panel.waves.borrow_mut().retain(|wave| wave.0 != id); self.panel.shown.set(0); }
    /// Now and then: the audio of a streamed song may have arrived in the meantime.
    pub fn panel_tick(self: &Rc<Self>) { if self.ui.global::<Player>().get_panel_open() && self.ui.global::<Panel>().get_wave().size().width == 0 { self.refresh_panel(); } }
    fn choose(self: &Rc<Self>, from: f64, to: f64, on: bool) {
        self.panel.active.set(None);
        self.set_loop(Some(from), Some(to.max(from + 0.05)), on);
        self.refresh_panel();
    }
    pub fn set_point(self: &Rc<Self>, end: bool) {
        if self.current().is_none() { return; }
        let (here, length) = (self.playback.position.get(), self.playback.duration.get());
        let (from, to) = self.playback.loop_range.get();
        if end { let from = from.filter(|from| *from < here).unwrap_or(0.0); self.choose(from, here, true); }
        else { let to = to.filter(|to| *to > here).unwrap_or(length); self.choose(here, to, self.playback.loop_on.get()); }
    }
    pub(super) fn bind_panel(self: &Rc<Self>) {
        let panel = self.ui.global::<Panel>();
        self.ui.global::<Player>().on_toggle_panel(self.hook(|app| app.toggle_panel(None)));
        panel.on_select(self.hook2(|app, from: f32, to: f32| { let length = app.playback.duration.get(); app.choose(from as f64 * length, to as f64 * length, app.playback.loop_on.get()); }));
        panel.on_set_a(self.hook(|app| app.set_point(false)));
        panel.on_set_b(self.hook(|app| app.set_point(true)));
        panel.on_edited(self.hook(|app| {
            let panel = app.ui.global::<Panel>();
            match (read_time(&panel.get_from()), read_time(&panel.get_to())) { (Some(from), Some(to)) if to > from && to <= app.playback.duration.get() + 0.5 => app.choose(from, to, app.playback.loop_on.get()), _ => app.toast_tr("Scrivi due tempi, per esempio 0:12.500") }
        }));
        panel.on_toggle(self.hook(|app| match app.playback.loop_range.get() {
            (Some(from), Some(to)) => { let on = !app.playback.loop_on.get(); app.set_loop(Some(from), Some(to), on); app.refresh_panel(); }
            _ => app.toast_tr("Seleziona prima una parte della canzone"),
        }));
        panel.on_clear(self.hook(|app| { app.panel.active.set(None); app.set_loop(None, None, false); app.refresh_panel(); }));
        panel.on_save(self.hook(|app| {
            let ((Some(from), Some(to)), Some(song)) = (app.playback.loop_range.get(), app.current()) else { return app.toast_tr("Seleziona prima una parte della canzone") };
            let count = app.db.borrow().loops(song.id).map_or(0, |loops| loops.len());
            let standard = format!("Loop {}", count + 1);
            app.ask_text(&tr("Salva loop"), &standard.clone(), "", move |app, name| {
                let added = app.db.borrow().add_loop(song.id, if name.is_empty() { &standard } else { name }, (from * 1000.0).round() as i64, (to * 1000.0).round() as i64);
                app.panel.active.set(app.checked(added));
                app.set_loop(Some(from), Some(to), true);
                app.refresh_panel();
            });
        }));
        panel.on_play_loop(self.hook1(|app, id: i32| {
            if app.panel.active.get() == Some(id as i64) && app.playback.loop_on.get() { app.set_loop(app.playback.loop_range.get().0, app.playback.loop_range.get().1, false); return app.refresh_panel(); }
            let Some(item) = app.find_loop(id as i64) else { return };
            app.panel.active.set(Some(item.id));
            app.set_loop(Some(item.start_ms as f64 / 1000.0), Some(item.end_ms as f64 / 1000.0), true);
            app.seek(item.start_ms as f64 / 1000.0);
            app.resume();
            app.refresh_panel();
        }));
        panel.on_cut(self.hook(|app| if let Some(song) = app.current() { let part = match app.playback.loop_range.get() { (Some(from), Some(to)) => Some((from, to)), _ => None }; app.open_cut(&song, part); }));
        panel.on_loop_menu(self.hook3(|app, id: i32, x, y| {
            let Some(item) = app.find_loop(id as i64) else { return };
            let (renamed, updated) = (item.clone(), item.clone());
            app.open_menu(&item.name.to_uppercase(), x, y, vec![
                entry(icon!("play"), &tr("Attiva"), move |app| app.ui.global::<Panel>().invoke_play_loop(id)),
                entry(icon!("edit"), &tr("Rinomina"), move |app| { let item = renamed.clone(); app.ask_text(&tr("Rinomina loop"), &renamed.name, "", move |app, name| if !name.is_empty() { let done = app.db.borrow().edit_loop(item.id, name, item.start_ms, item.end_ms); app.checked(done); app.refresh_panel(); }); }),
                entry(icon!("check"), &tr("Aggiorna con la selezione"), move |app| if let (Some(from), Some(to)) = app.playback.loop_range.get() { let done = app.db.borrow().edit_loop(updated.id, &updated.name, (from * 1000.0) as i64, (to * 1000.0) as i64); app.checked(done); app.refresh_panel(); }),
                line(),
                entry(icon!("trash"), &tr("Elimina"), move |app| { let done = app.db.borrow().delete_loop(id as i64); app.checked(done); app.toast(&trf("Loop eliminato", &[])); app.refresh_panel(); }).danger(),
            ]);
        }));
    }
    fn find_loop(self: &Rc<Self>, id: i64) -> Option<sonus::db::Loop> { let song = self.current()?.id; self.db.borrow().loops(song).ok()?.into_iter().find(|item| item.id == id) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn times_can_be_typed_in_many_ways() {
        assert_eq!((read_time("1:02.345"), read_time("62,5"), read_time(" 0:07 "), read_time("abc"), read_time("-3")), (Some(62.345), Some(62.5), Some(7.0), None, None));
        assert_eq!(exact(62.345), "1:02.345");
    }
}

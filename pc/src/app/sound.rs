//! Speed and effects, equalizer, sleep timer.
use super::{App, playback::Effects, text::{tr, trf}};
use crate::{Player, Sound};
use serde_json::{Map, Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use sonus::{db::{NewSong, Song}, dsp::{EQ_PRESETS, equalizer}, files};
use std::{cell::Cell, rc::Rc, time::{Duration, Instant}};

const CUSTOM: &str = "Personalizzato";
#[derive(Default)]
pub struct State { until: Cell<Option<(Instant, Duration)>> }

fn presets() -> [Effects; 4] {
    let standard = Effects::default();
    [standard.clone(), Effects { rate: 0.85, keep_pitch: false, wet: 0.45, size: 3.0, ..standard }, Effects { rate: 1.25, keep_pitch: false, ..Effects::default() }, Effects { rate: 1.35, keep_pitch: false, wet: 0.1, size: 1.2, ..Effects::default() }]
}

/// The response in dB as a soft line with its area, white on nothing.
fn curve_image(level: impl Fn(u32) -> f64) -> slint::Image {
    let (width, height) = (1000u32, 168u32);
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
    let pixels = buffer.make_mut_slice();
    let middle = height as f64 / 2.0;
    let place = |step: u32| (middle - level(step) * middle / 15.0).clamp(3.0, height as f64 - 4.0);
    let mut before = place(0);
    for x in 0..width {
        let line = place(x);
        let (top, bottom) = (line.min(before) - 1.2, line.max(before) + 1.2);
        for y in 0..height {
            let here = y as f64 + 0.5;
            let near = if here < top { top - here } else if here > bottom { here - bottom } else { 0.0 };
            let edge = (1.0 - near).clamp(0.0, 1.0);
            let area = if (here > line) == (here < middle) { 0.16 } else { 0.0 };
            pixels[(y * width + x) as usize] = slint::Rgba8Pixel { r: 255, g: 255, b: 255, a: (edge.max(area) * 255.0) as u8 };
        }
        before = line;
    }
    slint::Image::from_rgba8(buffer)
}

impl App {
    pub fn effects_shown(&self) {
        let (sound, effects) = (self.ui.global::<Sound>(), self.effects());
        sound.set_rate(effects.rate as f32); sound.set_keep_pitch(effects.keep_pitch); sound.set_wet(effects.wet as f32); sound.set_size(effects.size as f32); sound.set_bass(effects.bass as f32);
        let same = |preset: &Effects| (preset.rate - effects.rate).abs() < 0.006 && (preset.wet - effects.wet).abs() < 0.006 && preset.keep_pitch == effects.keep_pitch && (preset.wet == 0.0 || (preset.size - effects.size).abs() < 0.06);
        sound.set_preset(presets().iter().position(same).map_or(-1, |index| index as i32));
    }
    fn change_effects(self: &Rc<Self>, change: impl FnOnce(&mut Effects)) { let mut effects = self.effects(); change(&mut effects); self.set_effects(&effects); self.effects_shown(); }
    /// The current song with speed and effects becomes a new file in the library.
    fn export_song(self: &Rc<Self>) {
        let (Some(song), effects) = (self.current(), self.effects()) else { return };
        let mut words = Vec::new();
        if effects.rate < 0.996 && effects.wet > 0.004 { words.push("slowed + reverb".to_owned()); }
        else { if (effects.rate - 1.0).abs() > 0.004 { words.push(format!("{:.2}x", effects.rate)); } if effects.wet > 0.004 { words.push("reverb".into()); } }
        if effects.bass > 0.004 { words.push("bass boost".into()); }
        let name = format!("{} ({})", song.title, words.join(", "));
        self.ask_text(&tr("Salva come nuova canzone"), &name, "", move |app, title| {
            if title.is_empty() { return; }
            let (loader, song, title, options) = (app.loader.clone(), song.clone(), title.to_owned(), app.download_options());
            let effects = files::Effects { rate: effects.rate, keep_pitch: effects.keep_pitch, reverb: effects.wet, room: effects.size, bass: effects.bass };
            app.toast_tr("Creo la nuova canzone...");
            app.background(move || {
                let source = sonus::source::open_file(&loader.local_file(&song)?, Some(&options.ffmpeg))?;
                let output = files::unique_path(&options.music, &files::safe_name(&if song.artist.is_empty() { title.clone() } else { format!("{} - {title}", song.artist) }, "canzone"), "mp3");
                files::render_effects(&options.ffmpeg, source, &output, effects, &options.audio_quality)?;
                let _ = files::write_tags(&output, &title, &song.artist, &song.album, song.cover.as_deref().map(std::path::Path::new));
                anyhow::Ok((output, title, song))
            }, |app, made| if let Some((path, title, song)) = app.checked(made) { app.add_made_song(&path, &title, &song); });
        });
    }
    /// A file made from another song (cut, mix, effects) enters the library with its artist and cover.
    pub fn add_made_song(self: &Rc<Self>, path: &std::path::Path, title: &str, from: &Song) -> Option<i64> {
        let duration = files::read_tags(path, &self.paths.covers()).duration;
        let added = self.db.borrow().add_song(&NewSong { path: &path.to_string_lossy(), title, artist: &from.artist, album: &from.album, duration, cover: from.cover.as_deref(), source: "cut", url: from.url.as_deref(), hidden: false });
        let id = self.checked(added);
        self.refresh_page(false);
        self.toast(&trf("\"{}\" è nella libreria", &[title]));
        id
    }

    // ---------- equalizer ----------
    fn gains(&self) -> [f64; 10] { let mut gains = [0.0; 10]; if let Some(saved) = self.settings.borrow().get("eqGains").as_array() { for (gain, value) in gains.iter_mut().zip(saved) { *gain = value.as_f64().unwrap_or(0.0); } } gains }
    fn own_presets(&self) -> Map<String, Value> { self.settings.borrow().get("eqCustomPresets").as_object().cloned().unwrap_or_default() }
    fn preset(&self, name: &str) -> Option<[f64; 10]> {
        EQ_PRESETS.iter().find(|preset| preset.0 == name).map(|preset| preset.1).or_else(|| { let values: Vec<f64> = self.own_presets().get(name)?.as_array()?.iter().filter_map(Value::as_f64).collect(); values.try_into().ok() })
    }
    pub fn equalizer_shown(&self) {
        let sound = self.ui.global::<Sound>();
        let gains = self.gains();
        let (on, preamp, name) = { let settings = self.settings.borrow(); sound.set_balance(settings.float("eqBalance") as f32); (settings.bool("eqEnabled"), settings.float("eqPreamp"), settings.text("eqPreset").to_owned()) };
        sound.set_eq_on(on);
        sound.set_preamp(preamp as f32);
        // Changing the values in place keeps the slider being dragged alive
        let model = sound.get_gains();
        if slint::Model::row_count(&model) == 10 { for (index, gain) in gains.iter().enumerate() { slint::Model::set_row_data(&model, index, *gain as f32); } } else { sound.set_gains(ModelRc::new(VecModel::from(gains.map(|gain| gain as f32).to_vec()))); }
        let own = self.own_presets();
        sound.set_eq_own(own.contains_key(&name));
        let known = self.preset(&name).is_some();
        let mut names: Vec<SharedString> = EQ_PRESETS.iter().map(|preset| preset.0.into()).chain(own.keys().map(SharedString::from)).collect();
        if !known { names.push(CUSTOM.into()); }
        sound.set_eq_preset(if known { name.into() } else { CUSTOM.into() });
        if !slint::Model::iter(&sound.get_presets()).eq(names.iter().cloned()) { sound.set_presets(ModelRc::new(VecModel::from(names))); }
        let filters = equalizer(&gains, 48000.0);
        let level = |step: u32| { let frequency = 20.0 * 1000f64.powf(step as f64 / 999.0); preamp + filters.iter().map(|filter| filter.response_db(frequency, 48000.0)).sum::<f64>() };
        sound.set_curve(curve_image(level));
    }
    fn set_gains(&self, gains: [f64; 10], name: Option<&str>) {
        let current = name.map(str::to_owned).unwrap_or_else(|| self.settings.borrow().text("eqPreset").to_owned());
        let same = self.preset(&current).is_some_and(|preset| preset.iter().zip(&gains).all(|(a, b)| (a - b).abs() < 0.05));
        self.save_setting("eqGains", gains.map(|gain| (gain * 10.0).round() / 10.0).to_vec());
        self.save_setting("eqPreset", if same { current.as_str() } else { CUSTOM });
        if gains.iter().any(|gain| gain.abs() > 0.05) { self.save_setting("eqEnabled", true); }
        self.equalizer_changed();
    }
    fn equalizer_changed(&self) { self.apply_equalizer(); self.equalizer_shown(); }

    // ---------- sleep timer ----------
    fn sleep(self: &Rc<Self>, minutes: i32) {
        self.sound.until.set(None);
        self.playback.stop_after.set(minutes < 0);
        if minutes > 0 { let length = Duration::from_secs(minutes as u64 * 60); self.sound.until.set(Some((Instant::now() + length, length))); }
        self.sleep_tick();
    }
    /// Four times a second.
    pub fn sleep_tick(self: &Rc<Self>) {
        let sound = self.ui.global::<Sound>();
        let after = self.playback.stop_after.get();
        let on = after || self.sound.until.get().is_some();
        if sound.get_sleep_on() != on { sound.set_sleep_on(on); self.ui.global::<Player>().set_sleep_on(on); }
        if after { let (length, here) = (self.playback.duration.get(), self.playback.position.get()); sound.set_sleep_left(super::text::clock((length - here).ceil()).into()); sound.set_sleep_part(if length > 0.0 { (1.0 - here / length) as f32 } else { 0.0 }); return; }
        let Some((until, length)) = self.sound.until.get() else { sound.set_sleep_part(0.0); return };
        let left = until.saturating_duration_since(Instant::now());
        sound.set_sleep_left(super::text::clock(left.as_secs_f64().ceil()).into());
        sound.set_sleep_part((left.as_secs_f64() / length.as_secs_f64()) as f32);
        let volume = if self.playback.muted.get() { 0.0 } else { self.playback.volume.get().powi(2) };
        if left < Duration::from_secs(12) { self.engine.borrow_mut().set_volume(volume * left.as_secs_f32() / 12.0); }
        if left.is_zero() {
            self.sound.until.set(None);
            self.pause();
            self.engine.borrow_mut().set_volume(volume);
            self.toast_tr("Timer finito: buonanotte");
        }
    }

    pub(super) fn bind_sound(self: &Rc<Self>) {
        let (sound, player) = (self.ui.global::<Sound>(), self.ui.global::<Player>());
        let open = |sheet: &'static str| move |app: &Rc<App>| { let sound = app.ui.global::<Sound>(); app.effects_shown(); app.sleep_tick(); sound.set_sheet(if sound.get_sheet() == sheet { "" } else { sheet }.into()); };
        player.on_open_effects(self.hook(open("effects")));
        player.on_open_sleep(self.hook(open("sleep")));
        sound.on_set(self.hook2(|app, key: SharedString, value: f32| app.change_effects(|effects| { let value = value as f64; match key.as_str() { "rate" => effects.rate = (value * 100.0).round() / 100.0, "pitch" => effects.keep_pitch = value > 0.5, "wet" => effects.wet = value, "size" => effects.size = value, _ => effects.bass = value } })));
        sound.on_use_preset(self.hook1(|app, index: i32| if let Some(preset) = presets().get(index as usize) { app.change_effects(|effects| *effects = Effects { bass: effects.bass, ..preset.clone() }); }));
        sound.on_export_song(self.hook(|app| app.export_song()));
        sound.on_sleep(self.hook1(|app, minutes| app.sleep(minutes)));
        sound.on_eq_enable(self.hook1(|app, on: bool| { app.save_setting("eqEnabled", on); app.equalizer_changed(); }));
        sound.on_set_gain(self.hook2(|app, index: i32, gain: f32| { let mut gains = app.gains(); if let Some(place) = gains.get_mut(index as usize) { *place = gain as f64; } app.set_gains(gains, None); }));
        sound.on_set_preamp(self.hook1(|app, gain: f32| { app.save_setting("eqPreamp", (gain as f64 * 10.0).round() / 10.0); app.save_setting("eqEnabled", true); app.equalizer_changed(); }));
        sound.on_set_balance(self.hook1(|app, balance: f32| { app.save_setting("eqBalance", balance.round() as i64); app.equalizer_changed(); }));
        sound.on_macro(self.hook2(|app, key: SharedString, change: f32| {
            let shape = match key.as_str() { "bass" => [1.0, 1.0, 0.8, 0.4, 0.1, 0.0, 0.0, 0.0, 0.0, 0.0], "mid" => [0.0, 0.0, 0.0, 0.3, 0.8, 1.0, 0.8, 0.3, 0.0, 0.0], _ => [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.3, 0.7, 1.0, 1.0] };
            let mut gains = app.gains();
            for (gain, weight) in gains.iter_mut().zip(shape) { *gain = (*gain + change as f64 * weight).clamp(-12.0, 12.0); }
            app.set_gains(gains, None);
        }));
        sound.on_eq_use(self.hook1(|app, name: SharedString| if let Some(gains) = app.preset(&name) { app.set_gains(gains, Some(&name)); }));
        sound.on_eq_reset(self.hook(|app| { app.save_setting("eqPreamp", 0.0); app.save_setting("eqBalance", 0); app.set_gains([0.0; 10], Some("Piatto")); }));
        sound.on_eq_save(self.hook(|app| app.ask_text(&tr("Salva preset"), "", &tr("Nome del preset"), |app, name| {
            if name.is_empty() { return; }
            if name == CUSTOM || EQ_PRESETS.iter().any(|preset| preset.0 == name) { return app.toast_tr("Questo nome è già usato"); }
            let mut own = app.own_presets();
            own.insert(name.to_owned(), json!(app.gains().to_vec()));
            app.save_setting("eqCustomPresets", own);
            app.save_setting("eqPreset", name);
            app.equalizer_changed();
        })));
        sound.on_eq_delete(self.hook(|app| { let mut own = app.own_presets(); own.shift_remove(app.ui.global::<Sound>().get_eq_preset().as_str()); app.save_setting("eqCustomPresets", own); app.save_setting("eqPreset", CUSTOM); app.equalizer_changed(); }));
    }
}

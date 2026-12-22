//! Statistics, downloads and settings pages.
use super::{App, home::period, text::{self, spoken, tr, trf}};
use crate::{JobItem, Jobs, Options, Picker, SettingItem, Stats};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use sonus::{downloads::Stage, stats::Ranked};
use std::{cell::{Cell, RefCell}, rc::Rc};

pub const ACCENTS: [&str; 10] = ["#9B87F5", "#A970FF", "#5B8CFF", "#3D91F4", "#38C6D9", "#1ED760", "#7BD88F", "#FF8A1F", "#F2506B", "#FF4FA0"];
const BACKGROUNDS: [&str; 3] = ["plain", "glow", "song"];
const LIGHTS: [&str; 3] = ["low", "medium", "high"];
const GLOWS: [&str; 8] = ["#4C6FFF", "#7A3CFF", "#0FA3B1", "#1FA35C", "#D9438F", "#E0592A", "#C9A227", "#5A5F73"];
const BASES: [&str; 6] = ["#07070D", "#000000", "#0B1020", "#0A120E", "#130A10", "#101014"];
const CACHE: [i64; 4] = [512, 2048, 5120, 20480];

#[derive(Default)]
pub struct State { picking: RefCell<(String, String)>, jobs: Rc<VecModel<JobItem>>, items: Rc<VecModel<SettingItem>>, cache_size: Cell<Option<u64>> }

fn item(kind: &str, id: &str, title: &str, detail: &str) -> SettingItem { SettingItem { id: id.into(), kind: kind.into(), title: tr(title).into(), detail: if detail.is_empty() { Default::default() } else { tr(detail).into() }, ..Default::default() } }
fn hex(color: Color) -> String { format!("#{:02X}{:02X}{:02X}", color.red(), color.green(), color.blue()) }

impl App {
    // ---------- statistics ----------
    pub fn refresh_stats(self: &Rc<Self>) {
        let stats = self.ui.global::<Stats>();
        let index = stats.get_period();
        let chosen = period(index);
        let totals = self.checked(self.db.borrow().totals(chosen)).unwrap_or_default();
        stats.set_total(spoken(totals.listened_ms).into());
        stats.set_plays(totals.plays.to_string().into());
        stats.set_songs_count(totals.songs.to_string().into());
        stats.set_artists_count(totals.artists.to_string().into());
        let first = self.db.borrow().first_listen().unwrap_or(None).map_or(1.0, |first| ((sonus::db::now() - first) / 86400.0).ceil().max(1.0));
        let days = match index { 0 => 7.0, 1 => 30.0, 2 => 365.0, _ => f64::MAX }.min(first);
        stats.set_average(spoken(((totals.listened_ms - totals.estimated_ms) as f64 / days) as i64).into());
        stats.set_note(if totals.estimated_ms > 0 { trf("Comprende {} stimate dalle versioni prima della 2.0, che contavano solo le riproduzioni", &[&spoken(totals.estimated_ms)]).into() } else { Default::default() });
        let songs = self.checked(self.db.borrow().top_songs(chosen, 50)).unwrap_or_default();
        let artists = self.checked(self.db.borrow().top_artists(chosen, 50)).unwrap_or_default();
        let heard = self.db.borrow().all_listened().unwrap_or_default();
        let mut favorites: Vec<Ranked> = self.db.borrow().favorites().unwrap_or_default().into_iter().map(|song| Ranked { song_id: Some(song.id), name: song.title, artist: song.artist, listened_ms: heard.get(&song.id).copied().unwrap_or(0), plays: 0, estimated: false }).collect();
        favorites.sort_by_key(|song| -song.listened_ms);
        for (list, round, set) in [(songs, false, 0), (artists, true, 1), (favorites, false, 2)] {
            let model = ModelRc::new(VecModel::from(self.ranking(&list, round).0));
            match set { 0 => stats.set_songs(model), 1 => stats.set_artists(model), _ => stats.set_favorites(model) }
        }
    }

    // ---------- downloads ----------
    pub fn refresh_jobs(&self) {
        let items: Vec<JobItem> = self.downloads.list().into_iter().rev().map(|job| JobItem {
            id: job.id as i32, title: job.task.title().into(), progress: job.progress.clamp(0.0, 1.0) as f32, active: job.stage.active(), failed: job.stage == Stage::Failed, done: job.stage == Stage::Done, detail: Default::default(),
            stage: match job.stage { Stage::Queued => tr("In coda"), Stage::Search => tr("Cerco la versione giusta..."), Stage::Download => trf("Scarico: {}%", &[&((job.progress * 100.0) as i64).to_string()]), Stage::Convert => tr("Preparo il file..."), Stage::Video => tr("Scarico il video..."), Stage::Done => tr("Completato"), Stage::Failed => format!("{}: {}", tr("Non riuscito"), job.error) }.into(),
        }).collect();
        let model = &self.pages.jobs;
        if model.row_count() == items.len() { for (index, item) in items.into_iter().enumerate() { if model.row_data(index).as_ref() != Some(&item) { model.set_row_data(index, item); } } } else { model.set_vec(items); }
    }

    // ---------- settings ----------
    fn settings_items(&self, section: i32) -> Vec<SettingItem> {
        let settings = self.settings.borrow();
        let switch = |id: &str, title: &str, detail: &str| SettingItem { on: settings.bool(id), ..item("switch", id, title, detail) };
        let choice = |id: &str, title: &str, detail: &str, options: &[&str], current: usize| SettingItem { options: ModelRc::new(VecModel::from(options.iter().map(|text| SharedString::from(tr(text))).collect::<Vec<_>>())), current: current as i32, ..item("choice", id, title, detail) };
        let button = |id: &str, title: &str, detail: &str, text: &str| SettingItem { text: tr(text).into(), ..item("button", id, title, detail) };
        let place = |id: &str, values: &[&str]| values.iter().position(|value| *value == settings.text(id)).unwrap_or(0);
        let swatches = |id: &str, title: &str, values: &[&str]| SettingItem { colors: ModelRc::new(VecModel::from(values.iter().filter_map(|text| super::color(text)).collect::<Vec<_>>())), current: values.iter().position(|value| value.eq_ignore_ascii_case(settings.text(id))).map_or(-1, |index| index as i32), ..item("swatches", id, title, "") };
        let own = |id: &str, title: &str| SettingItem { color: super::color(settings.text(id)).unwrap_or_default(), text: settings.text(id).to_uppercase().into(), ..item("color", id, title, "") };
        let mut background = vec![item("title", "", "SFONDO", ""), swatches("base", "Colore dello sfondo", &BASES), own("base", "Sfondo su misura"),
            choice("background", "Stile dello sfondo", "", &["Tinta unita", "Luce soffusa", "Copertina sfocata"], place("background", &BACKGROUNDS))];
        if settings.text("background") != "plain" {
            background.push(choice("backgroundLight", "Luminosità dello sfondo", "", &["Bassa", "Media", "Alta"], place("backgroundLight", &LIGHTS)));
            background.push(switch("backgroundTwo", "Due colori", "Aggiunge una seconda luce accanto al colore principale"));
            if settings.bool("backgroundTwo") { background.push(swatches("glow", "Seconda luce", &GLOWS)); background.push(own("glow", "Seconda luce su misura")); }
        }
        match section {
            0 => [vec![
                item("title", "", "COLORI", ""), swatches("accent", "Colore principale", &ACCENTS), own("accent", "Colore principale su misura"), button("resetColors", "Colori originali", "", "Ripristina"),
            ], background, vec![
                item("title", "", "EFFETTI", ""), switch("fxTransitions", "Animazioni", "Pulsanti e finestre si muovono con dolcezza"), switch("fxCoverColors", "Colori della canzone", "L'interfaccia prende i colori di quello che ascolti"),
                choice("songColorSource", "Prendi i colori da", "", &["Copertina", "Video", "Colore scelto"], ["cover", "video", "custom"].iter().position(|value| *value == settings.text("songColorSource")).unwrap_or(0)), own("songColorCustom", "Colore scelto per le canzoni"),
                switch("fxVisualizer", "Barre a ritmo", "Si muovono con la musica nella pagina della canzone"), switch("fxMicro", "Piccoli effetti", "Il cuore che esplode, la copertina che pulsa sui bassi"),
                item("title", "", "LINGUA", ""), SettingItem { text: if settings.text("language") == "en" { "English" } else { "Italiano" }.into(), ..item("dropdown", "language", "Lingua", "Cambia subito, senza riavviare") },
            ]].concat(),
            1 => vec![
                item("title", "", "ASCOLTO", ""), choice("crossfadeMs", "Passaggio tra le canzoni", "Una sfuma mentre l'altra comincia", &["No", "2 s", "4 s", "8 s", "12 s"], [0, 2000, 4000, 8000, 12000].iter().position(|value| *value == settings.int("crossfadeMs")).unwrap_or(0)),
                switch("fxSongFade", "Dissolvenza all'inizio e alla fine", ""), button("equalizer", "Equalizzatore", "", "Apri"),
                item("title", "", "MEMORIA", ""), choice("audioCacheMb", "Canzoni già ascoltate", "Restano pronte sul disco e partono subito. Le più vecchie si cancellano da sole", &["512 MB", "2 GB", "5 GB", "20 GB"], CACHE.iter().position(|value| *value == settings.int("audioCacheMb")).unwrap_or(1)),
                SettingItem { text: tr("Svuota").into(), ..SettingItem { detail: self.pages.cache_size.get().map(|size| trf("Occupa {} MB", &[&(size >> 20).to_string()])).unwrap_or_default().into(), ..item("button", "clearCache", "Spazio usato", "") } },
            ],
            2 => vec![
                item("title", "", "LIBRERIA", ""), SettingItem { detail: self.download_options_of(&settings).to_string_lossy().as_ref().into(), ..button("musicDir", "Cartella musica", "", "Cambia") }, switch("copyImported", "Copia i file importati nella cartella musica", ""),
                item("title", "", "DOWNLOAD", ""), switch("streamOnly", "Solo streaming", "Le canzoni di YouTube si aggiungono senza scaricarle: non occupano spazio, ma serve internet"),
                choice("audioQuality", "Qualità MP3 (kbps)", "", &["128", "192", "256", "320"], place("audioQuality", &["128", "192", "256", "320"])), switch("autoVideo", "Salva anche il video", "Insieme alle canzoni che scarichi"), switch("autoLyrics", "Trova i testi da solo", ""),
                choice("searchResults", "Risultati della ricerca", "", &["15", "25", "40"], [15, 25, 40].iter().position(|value| *value == settings.int("searchResults")).unwrap_or(1)),
            ],
            3 => vec![
                item("title", "", "VIDEO", ""), switch("streamVideo", "Mostra il video in streaming", "Quando non è scaricato"), choice("videoQuality", "Qualità", "", &["480p", "720p", "1080p"], place("videoQuality", &["480", "720", "1080"])),
                choice("videoFps", "Fluidità", "Più immagini al secondo, più lavoro per il PC", &["Automatica", "24", "30", "60"], [0, 24, 30, 60].iter().position(|value| *value == settings.int("videoFps")).unwrap_or(0)), switch("pauseVideoInBackground", "Ferma il video quando non si vede", "Se un gioco o un'altra finestra copre Sonus, il PC resta libero"),
            ],
            _ => vec![
                item("title", "", "DISCORD", ""), switch("discordPresence", "Mostra su Discord cosa ascolti", "Con tempo e copertina"), SettingItem { text: settings.text("discordClientId").into(), ..item("text", "discordClientId", "ID app Discord", "Crea un'app su discord.com/developers e incolla qui il suo ID") },
                item("title", "", "AGGIORNAMENTI", ""), switch("autoCheckUpdates", "Controlla da solo se c'è una nuova versione", ""), button("checkUpdates", "Nuova versione di Sonus", "", "Controlla ora"), button("installFile", "Aggiorna da un file", "Se hai ricevuto un Sonus_Setup", "Scegli"), button("engine", "Motore YouTube", "Si aggiorna da solo ogni giorno. Serve se YouTube smette di funzionare", "Aggiorna"),
                item("title", "", "ASSISTENZA", ""), button("dataFolder", "Cartella dati", "", "Apri"), button("diagnostics", "Diagnostica", "Copia il registro per farlo controllare: non contiene password", "Copia"),
                item("title", "", "INFORMAZIONI", ""), button("slint", "Interfaccia fatta con Slint", "Sonus usa anche FFmpeg, yt-dlp, Deno e Python", "slint.dev"),
            ],
        }
    }
    fn download_options_of(&self, settings: &sonus::config::Settings) -> std::path::PathBuf { settings.get("musicDir").as_str().filter(|text| !text.is_empty()).map_or_else(|| self.paths.music(), Into::into) }
    pub fn refresh_settings(&self) {
        let options = self.ui.global::<Options>();
        options.set_version(sonus::config::VERSION.into());
        options.set_sections(ModelRc::new(VecModel::from(["Aspetto", "Ascolto", "Libreria", "Video", "Generali"].iter().map(|name| SharedString::from(match *name { "Aspetto" => tr("Aspetto"), "Ascolto" => tr("Ascolto"), "Libreria" => tr("Libreria"), "Video" => tr("Video"), _ => tr("Generali") })).collect::<Vec<_>>())));
        let items = self.settings_items(options.get_section());
        let model = &self.pages.items;
        if model.row_count() == items.len() && model.iter().zip(&items).all(|(old, new)| old.id == new.id && old.kind == new.kind) { for (index, item) in items.into_iter().enumerate() { model.set_row_data(index, item); } } else { model.set_vec(items); }
        if options.get_section() == 1 && self.pages.cache_size.get().is_none() {
            let folder = self.paths.audio_cache();
            self.background(move || std::fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|entry| entry.metadata().ok()).map(|data| data.len()).sum::<u64>(), |app, size| { app.pages.cache_size.set(Some(size)); app.refresh_settings(); });
        }
    }
    fn setting_changed(self: &Rc<Self>, id: &str) {
        match id {
            "accent" | "glow" | "base" | "background" | "backgroundLight" | "backgroundTwo" | "fxTransitions" | "fxCoverColors" | "songColorSource" | "songColorCustom" => self.apply_colors(),
            "fxSongFade" => self.apply_equalizer(),
            "musicDir" | "audioQuality" | "videoQuality" => self.downloads.set_options(self.download_options()),
            "audioCacheMb" => { self.trim_cache(self.settings.borrow().int("audioCacheMb") as u64); self.pages.cache_size.set(None); }
            "discordPresence" => self.apply_discord(),
            "language" => { text::set_english(self.settings.borrow().text("language") == "en"); self.refresh_playlists(); self.song_shown(); }
            _ => {}
        }
        let _ = self.settings.borrow_mut().save();
        self.refresh_settings();
    }
    /// Keeps the played songs under this size; the one playing now is never touched.
    pub fn trim_cache(self: &Rc<Self>, megabytes: u64) {
        let (cache, current) = (self.loader.cache.clone(), self.current().and_then(|song| song.stream_target().map(str::to_owned)));
        self.background(move || { let keep = current.and_then(|target| cache.file(&target)); let _ = cache.trim(megabytes << 20, keep.as_deref()); }, |app, ()| { app.pages.cache_size.set(None); if app.page() == "settings" { app.refresh_settings(); } });
    }
    fn picker_shown(&self) {
        let picker = self.ui.global::<Picker>();
        let color = Color::from_hsva(picker.get_hue(), picker.get_saturation(), picker.get_light(), 1.0);
        picker.set_code(hex(color).into());
    }

    pub(super) fn bind_pages(self: &Rc<Self>) {
        let stats = self.ui.global::<Stats>();
        stats.on_period_changed(self.hook1(|app, _| app.refresh_stats()));
        stats.on_play(self.hook1(|app, index: i32| {
            let ids: Vec<i64> = app.ui.global::<Stats>().get_songs().iter().map(|row| row.id as i64).collect();
            let wanted = ids.get(index as usize).copied();
            let songs = app.db.borrow().songs_by_ids(&ids);
            let songs = app.checked(songs).unwrap_or_default();
            match songs.iter().position(|song| Some(song.id) == wanted) { Some(place) => app.play_songs(songs, Some(place), None), None => app.toast_tr("Questa canzone non è più nella libreria") }
        }));
        let jobs = self.ui.global::<Jobs>();
        jobs.set_items(ModelRc::from(self.pages.jobs.clone()));
        jobs.on_retry(self.hook1(|app, id: i32| app.downloads.retry(id as u64)));
        jobs.on_cancel(self.hook1(|app, id: i32| app.downloads.cancel(id as u64)));
        jobs.on_clear(self.hook(|app| app.downloads.clear_finished()));
        jobs.on_open_folder(self.hook(|app| { let _ = std::process::Command::new("explorer").arg(app.download_options().music).spawn(); }));
        let options = self.ui.global::<Options>();
        options.set_items(ModelRc::from(self.pages.items.clone()));
        options.on_opened(self.hook1(|app, _| app.refresh_settings()));
        options.on_toggled(self.hook2(|app, id: SharedString, on: bool| { app.save_setting(&id, on); app.setting_changed(&id); }));
        options.on_typed(self.hook2(|app, id: SharedString, text: SharedString| { let text = if id == "discordClientId" { text.chars().filter(char::is_ascii_digit).collect() } else { text.to_string() }; app.save_setting(&id, text); if id == "discordClientId" { app.apply_discord(); } }));
        options.on_chosen(self.hook2(|app, id: SharedString, index: i32| {
            let index = index as usize;
            let value: serde_json::Value = match id.as_str() {
                "background" => BACKGROUNDS[index].into(), "backgroundLight" => LIGHTS[index].into(),
                "songColorSource" => ["cover", "video", "custom"][index].into(), "crossfadeMs" => [0, 2000, 4000, 8000, 12000][index].into(), "audioCacheMb" => CACHE[index].into(),
                "audioQuality" => ["128", "192", "256", "320"][index].into(), "searchResults" => [15, 25, 40][index].into(), "videoQuality" => ["480", "720", "1080"][index].into(), "videoFps" => [0, 24, 30, 60][index].into(), _ => return };
            app.save_setting(&id, value);
            app.setting_changed(&id);
        }));
        options.on_swatch(self.hook2(|app, id: SharedString, index: i32| { let list: &[&str] = match id.as_str() { "accent" => &ACCENTS, "glow" => &GLOWS, _ => &BASES }; if let Some(color) = list.get(index as usize) { app.save_setting(&id, *color); app.setting_changed(&id); } }));
        options.on_dropdown(self.hook3(|app, id: SharedString, x: f32, y: f32| if id == "language" {
            let current = app.settings.borrow().text("language").to_owned();
            let list = [("it", "Italiano"), ("en", "English")].map(|(code, name)| super::menu::entry(slint::Image::default(), name, move |app| { app.save_setting("language", code); app.setting_changed("language"); app.stage_song(); }).checked(current == code || (code == "it" && current != "en")));
            app.open_menu(&tr("LINGUA"), x, y, list.into());
        }));
        options.on_pressed(self.hook1(|app, id: SharedString| app.setting_pressed(&id)));
        let picker = self.ui.global::<Picker>();
        picker.on_moved(self.hook(|app| { app.picker_shown(); let id = app.pages.picking.borrow().0.clone(); app.save_setting(&id, app.ui.global::<Picker>().get_code().as_str()); app.apply_colors(); }));
        picker.on_code_typed(self.hook1(|app, code: SharedString| if let Some(color) = super::color(&code) { let (hsv, picker) = (color.to_hsva(), app.ui.global::<Picker>()); picker.set_hue(hsv.hue); picker.set_saturation(hsv.saturation); picker.set_light(hsv.value); let id = app.pages.picking.borrow().0.clone(); app.save_setting(&id, code.as_str()); app.apply_colors(); }));
        picker.on_done(self.hook1(|app, keep: bool| {
            let (id, old) = app.pages.picking.borrow().clone();
            if !keep { app.save_setting(&id, old); }
            app.ui.global::<Picker>().set_open(false);
            app.setting_changed(&id);
        }));
    }
    fn setting_pressed(self: &Rc<Self>, id: &str) {
        match id {
            "accent" | "glow" | "base" | "songColorCustom" => {
                let old = self.settings.borrow().text(id).to_owned();
                let (hsv, picker) = (super::color(&old).unwrap_or_default().to_hsva(), self.ui.global::<Picker>());
                *self.pages.picking.borrow_mut() = (id.to_owned(), old.clone());
                picker.set_hue(hsv.hue); picker.set_saturation(hsv.saturation); picker.set_light(hsv.value); picker.set_code(old.as_str().into()); picker.set_title(tr("Scegli un colore").into()); picker.set_open(true);
            }
            "resetColors" => { for (key, value) in [("accent", ACCENTS[0]), ("glow", GLOWS[0]), ("base", BASES[0]), ("background", "glow"), ("backgroundLight", "low")] { self.save_setting(key, value); } self.save_setting("backgroundTwo", false); self.setting_changed("accent"); }
            "equalizer" => self.go("equalizer"),
            "clearCache" => self.confirm(&tr("Svuotare la memoria delle canzoni?"), &tr("Le canzoni restano nella libreria: la prossima volta ci metteranno qualche secondo in più a partire."), &tr("Svuota"), true, |app| { app.trim_cache(0); app.toast_tr("Memoria svuotata"); }),
            "musicDir" => { let dialog = rfd::FileDialog::new().set_parent(&self.ui.window().window_handle()).set_directory(self.download_options().music); self.background(move || dialog.pick_folder(), |app, folder| if let Some(folder) = folder { app.save_setting("musicDir", folder.to_string_lossy().into_owned()); app.setting_changed("musicDir"); }); }
            "engine" => { self.toast_tr("Aggiorno il motore YouTube..."); let engine = self.paths.data.join("engine"); self.background(move || sonus::updates::update_engine(&engine, true), |app, done| if let Some(new) = app.checked(done) { app.toast_tr(if new { "Motore aggiornato: vale dal prossimo avvio" } else { "Il motore è già aggiornato" }); }); }
            "dataFolder" => { let _ = std::process::Command::new("explorer").arg(&self.paths.data).spawn(); }
            "diagnostics" => self.copy_diagnostics(),
            "checkUpdates" => self.check_release(true),
            "installFile" => self.pick_file("Aggiornamento di Sonus", &["exe"], |app, path| app.run_setup(path)),
            "slint" => super::lists::open_link("https://slint.dev"),
            _ => sonus::log!("[Impostazioni] {id} non ancora collegato"),
        }
    }
}

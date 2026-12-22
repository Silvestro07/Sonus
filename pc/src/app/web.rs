//! Search, "Scopri", artist and album pages, Spotify imports and the quick search (Ctrl+K).
use super::{App, lists::open_link, menu::{entry, icon, line}, on_ui, text::{self, clock, songs, tr, trf}};
use crate::{Finder, FoundItem, Quick, QuickItem, Songs, TileItem, Web, WebItem, WebSection};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use sonus::{db::{NewSong, STREAM_PREFIX, Song}, downloads::{self, Task}, files, matching::{self, SURE}, web::{self, Album, Artist, Items, Section, Track}, youtube::Found};
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, rc::Rc, sync::{Arc, atomic::{AtomicBool, Ordering}}};

/// A list of web songs with what is shown above it.
#[derive(Clone, Default)]
struct View { tracks: Vec<Track>, kind: &'static str, title: String, detail: String, image: Option<String>, round: bool, header: bool, spotify: bool, note: String, found: Vec<Track>, more: Vec<Section> }
#[derive(Clone, Copy, PartialEq)]
enum Match { Waiting, Sure, Doubtful, Missing }
struct Import { tracks: Vec<Track>, ids: Vec<i64>, states: Vec<Match>, choices: Vec<Vec<Found>>, stop: Arc<AtomicBool> }
enum Do { Song(i64), Playlist(i64), Artist(String), Page(&'static str), Import, NewPlaylist, Online(String), Mode(&'static str) }

#[derive(Default)]
pub struct State {
    search: RefCell<View>, page: RefCell<View>, before: RefCell<Vec<View>>, turn: Cell<u64>, items: Rc<VecModel<WebItem>>, known: RefCell<HashMap<String, i64>>, discover: RefCell<Vec<Section>>, built: Cell<f64>,
    pictures: RefCell<HashMap<String, Image>>, asked: RefCell<HashSet<String>>, import: RefCell<Option<Import>>, checking: Cell<Option<usize>>, quick: RefCell<Vec<Do>>,
}

impl App {
    fn web(&self) -> Web<'_> { self.ui.global::<Web>() }
    fn view(&self) -> std::cell::Ref<'_, View> { if self.page() == "web" { self.web_state.page.borrow() } else { self.web_state.search.borrow() } }
    fn tracks(&self) -> Vec<Track> { self.view().tracks.clone() }

    // ---------- pictures from the internet ----------
    fn web_image(&self, url: Option<&str>) -> Image {
        let Some(url) = url.filter(|url| url.starts_with("https://")) else { return Image::default() };
        if let Some(image) = self.web_state.pictures.borrow().get(url) { return image.clone(); }
        if self.web_state.asked.borrow_mut().insert(url.to_owned()) {
            let url = url.to_owned();
            PICTURES.with(|pool| pool.send(Box::new(move || { let picture = super::nowplaying::web_picture(&url).map(|buffer| square(&buffer)); on_ui(move |app| app.web_image_ready(url, picture)); })));
        }
        Image::default()
    }
    fn web_image_ready(&self, url: String, picture: Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>>) {
        self.web_state.asked.borrow_mut().remove(&url);
        let Some(picture) = picture else { return };
        let image = Image::from_rgba8(picture);
        { let mut pictures = self.web_state.pictures.borrow_mut(); if pictures.len() > 600 { pictures.clear(); } pictures.insert(url.clone(), image.clone()); }
        { let view = self.view(); if view.image.as_deref() == Some(&url) { self.web().set_picture(image.clone()); }
          for (index, _) in view.tracks.iter().enumerate().filter(|(_, track)| track.image.as_deref() == Some(&url)) { if let Some(mut item) = self.web_state.items.row_data(index) { item.picture = image.clone(); self.web_state.items.set_row_data(index, item); } }
          self.shelf_picture(&view.more, &self.web().get_more(), &url, &image); }
        self.shelf_picture(&self.web_state.discover.borrow(), &self.web().get_sections(), &url, &image);
    }
    fn shelf_picture(&self, sections: &[Section], shown: &ModelRc<WebSection>, url: &str, image: &Image) {
        for (section, shown) in sections.iter().zip(shown.iter()) { for (index, address) in addresses(&section.items).into_iter().enumerate() { if address == Some(url) && let Some(mut tile) = shown.tiles.row_data(index) { tile.picture = image.clone(); shown.tiles.set_row_data(index, tile); } } }
    }
    fn shelves(&self, sections: &[Section]) -> ModelRc<WebSection> {
        ModelRc::new(VecModel::from(sections.iter().map(|section| {
            let tile = |title: &str, subtitle: &str, image: Option<&str>| TileItem { id: 0, title: title.into(), subtitle: subtitle.into(), picture: self.web_image(image) };
            let tiles: Vec<TileItem> = match &section.items { Items::Tracks(list) => list.iter().map(|track| tile(&track.title, &track.artist, track.image.as_deref())).collect(), Items::Artists(list) => list.iter().map(|artist| tile(&artist.name, "", Some(&artist.image))).collect(), Items::Albums(list) => list.iter().map(|album| tile(&album.title, if album.artist.is_empty() { album.date.get(..4).unwrap_or("") } else { &album.artist }, Some(&album.image))).collect() };
            WebSection { title: if section.name.is_empty() { tr(&section.title) } else { trf(&section.title, &[&section.name]) }.into(), round: matches!(section.items, Items::Artists(_)), tiles: ModelRc::new(VecModel::from(tiles)) }
        }).collect::<Vec<_>>()))
    }

    // ---------- showing a list ----------
    fn read_known(self: &Rc<Self>) { let known = self.db.borrow().known_songs(); *self.web_state.known.borrow_mut() = self.checked(known).unwrap_or_default().into_iter().filter(|song| !song.hidden).map(|song| (web::key(&song.title, &song.artist), song.id)).collect(); }
    fn web_item(&self, index: usize, track: &Track) -> WebItem {
        let import = self.web_state.import.borrow();
        let matched = import.as_ref().filter(|import| import.tracks.get(index) == Some(track)).map(|import| import.states[index]);
        let known = self.web_state.known.borrow().contains_key(&track.key());
        let (state, note) = match matched { Some(Match::Waiting) => (3, tr("In attesa")), Some(Match::Doubtful) => (2, String::new()), Some(Match::Missing) => (3, tr("Non trovata")), _ if known => (1, String::new()), _ => (0, String::new()) };
        WebItem { title: track.title.as_str().into(), artist: track.artist.as_str().into(), album: track.album.as_str().into(), length: if track.duration > 0.0 { clock(track.duration) } else { String::new() }.into(), views: track.views.map(text::views).unwrap_or_default().into(), picture: self.web_image(track.image.as_deref()), state, note: note.into() }
    }
    pub fn refresh_web(self: &Rc<Self>) {
        self.read_known();
        let (web, view) = (self.web(), self.view());
        let items: Vec<WebItem> = view.tracks.iter().enumerate().map(|(index, track)| self.web_item(index, track)).collect();
        if self.web_state.items.row_count() == items.len() { for (index, item) in items.into_iter().enumerate() { self.web_state.items.set_row_data(index, item); } } else { web.set_scroll(0.0); self.web_state.items.set_vec(items); }
        web.set_has_header(view.header);
        web.set_sortable(!view.found.is_empty());
        web.set_order((self.settings.borrow().text("searchOrder") == "relevance") as i32);
        web.set_header_kind(tr(view.kind).into());
        web.set_title(view.title.as_str().into());
        web.set_detail(if view.detail.is_empty() { songs(view.tracks.len()) } else { format!("{} · {}", songs(view.tracks.len()), view.detail) }.into());
        web.set_round(view.round);
        web.set_picture(self.web_image(view.image.as_deref()));
        web.set_note(view.note.as_str().into());
        web.set_more(self.shelves(&view.more));
        let imported = self.web_state.import.borrow().as_ref().is_some_and(|import| import.tracks == view.tracks);
        web.set_import_text(if view.tracks.is_empty() || imported || view.round { Default::default() } else { tr("Importa come playlist").into() });
        drop(view);
        self.import_progress();
        let query = web.get_query().trim().to_owned();
        if query.is_empty() && self.web_state.search.borrow().tracks.is_empty() { self.web_state.search.borrow_mut().note = tr("Scrivi e premi Invio. Puoi incollare anche il link di un video o di una playlist di YouTube, oppure di una playlist, un album o un brano di Spotify."); web.set_note(self.view().note.as_str().into()); }
    }
    /// Results in the library, while typing.
    fn search_typed(self: &Rc<Self>) {
        let query = self.web().get_query().trim().to_owned();
        if web::is_spotify(&query) || web::is_link(&query) { self.web().set_tab(1); return self.search_online(); }
        self.web().set_tab(0);
        self.refresh_list(true);
    }
    pub fn search_online(self: &Rc<Self>) {
        let web = self.web();
        let query = web.get_query().trim().to_owned();
        if query.is_empty() { return; }
        web.set_tab(1);
        web.set_busy(true);
        let turn = self.web_state.turn.get() + 1;
        self.web_state.turn.set(turn);
        let spotify = web::is_spotify(&query);
        *self.web_state.search.borrow_mut() = View { note: tr(if spotify { "Leggo il link di Spotify..." } else { "Cerco su YouTube..." }), ..Default::default() };
        self.refresh_web();
        let (youtube, limit) = (self.youtube.clone(), self.settings.borrow().int("searchResults"));
        let by_views = self.settings.borrow().text("searchOrder") != "relevance";
        self.background(move || -> anyhow::Result<View> {
            if spotify {
                let found = youtube.spotify(&query)?;
                let kind = match found.kind.as_str() { "album" => "ALBUM DI SPOTIFY", "track" => "BRANO DI SPOTIFY", _ => "PLAYLIST DI SPOTIFY" };
                return Ok(View { tracks: found.tracks.into_iter().map(Track::from).collect(), kind, title: found.name, detail: found.detail, image: found.image, header: true, spotify: true, ..Default::default() });
            }
            let found = youtube.search(&query, limit)?;
            let mut tracks: Vec<Track> = found.entries.iter().map(Track::from_youtube).collect();
            // A playlist and a single video keep their own order
            let original = if found.playlist.is_none() && !web::is_link(&query) { tracks.clone() } else { Vec::new() };
            if by_views && !original.is_empty() { web::by_views(&mut tracks); }
            Ok(View { header: found.playlist.is_some(), kind: "PLAYLIST DI YOUTUBE", title: found.playlist.unwrap_or_default(), image: tracks.first().and_then(|track| track.image.clone()), tracks, found: original, ..Default::default() })
        }, move |app, found| {
            if app.web_state.turn.get() != turn { return; }
            app.web().set_busy(false);
            *app.web_state.search.borrow_mut() = match found {
                Ok(view) if view.tracks.is_empty() => View { note: tr("Nessun risultato"), ..Default::default() }, Ok(view) => view,
                Err(error) => { sonus::log!("[Ricerca] {error:#}"); View { note: if spotify { tr("Non riesco a leggere questo link di Spotify: la playlist deve essere pubblica.") } else { format!("{error}") }, ..Default::default() } }
            };
            if app.page() == "search" { app.refresh_web(); }
            // The first results start at once if one of them is chosen
            let first: Vec<Song> = app.web_state.search.borrow().tracks.iter().filter(|_| !spotify).take(2).map(|track| Song { path: format!("{STREAM_PREFIX}{}", track.target()), ..Default::default() }).collect();
            let next = app.queue.borrow().upcoming(1);
            let loader = app.loader.clone();
            std::thread::spawn(move || loader.preload(&[next, first].concat()));
        });
    }

    fn set_order(self: &Rc<Self>, order: i32) {
        self.save_setting("searchOrder", if order == 1 { "relevance" } else { "views" });
        { let mut view = self.web_state.search.borrow_mut(); view.tracks = view.found.clone(); if order == 0 { web::by_views(&mut view.tracks); } }
        self.web().set_scroll(0.0);
        self.refresh_web();
    }

    // ---------- web songs become songs ----------
    /// Hidden in the database until the user saves them, so history, hearts and minutes work for them too.
    fn web_songs(self: &Rc<Self>, tracks: &[Track], save: bool) -> Vec<Song> {
        let mut missing = Vec::new();
        let ids: Vec<i64> = tracks.iter().filter_map(|track| {
            let target = track.target();
            let path = format!("{STREAM_PREFIX}{target}");
            let db = self.db.borrow();
            let known = self.web_state.known.borrow().get(&track.key()).copied().filter(|_| track.url.is_none());
            let old = known.or_else(|| db.song_by_path(&path).ok().flatten().map(|song| song.id)).or_else(|| track.url.as_ref().and_then(|url| db.song_by_url(url).ok().flatten()).map(|song| song.id));
            if let Some(id) = old { if save { let _ = db.unhide(&[id]); } if db.song(id).ok().flatten().is_some_and(|song| song.cover.is_none()) { missing.push((id, track.clone())); } return Some(id); }
            let added = db.add_song(&NewSong { path: &path, title: &track.title, artist: &track.artist, album: &track.album, duration: track.duration, cover: None, source: "youtube", url: track.url.as_deref(), hidden: !save });
            drop(db);
            let id = self.checked(added)?;
            missing.push((id, track.clone()));
            Some(id)
        }).collect();
        if !missing.is_empty() {
            let covers = self.paths.covers();
            std::thread::spawn(move || for (id, track) in missing {
                let cover = match track.url.as_deref().and_then(web::video_id) {
                    Some(video) => downloads::video_cover(&covers, video),
                    None => track.image.as_deref().and_then(|url| sonus::net::get_bytes(url, 8 << 20).ok()).and_then(|data| files::save_cover(&covers, &data).ok()),
                };
                if let Some(cover) = cover { on_ui(move |app| { let done = app.db.borrow().set_cover(id, &cover.to_string_lossy()); app.checked(done); app.reload_song(id); }); }
            });
        }
        let found = self.db.borrow().songs_by_ids(&ids);
        self.checked(found).unwrap_or_default()
    }
    fn play_tracks(self: &Rc<Self>, tracks: &[Track], start: Option<usize>, shuffle: Option<bool>) { let songs = self.web_songs(tracks, false); self.play_songs(songs, start, shuffle); }
    fn save_tracks(self: &Rc<Self>, tracks: &[Track]) {
        let saved = self.web_songs(tracks, true);
        self.toast(&if saved.len() == 1 { trf("\"{}\" è nella libreria", &[&saved[0].title]) } else { trf("Aggiunte: {}", &[&songs(saved.len())]) });
        self.refresh_web();
    }
    fn download_tracks(self: &Rc<Self>, tracks: &[Track], playlist: Option<i64>) {
        let with_video = self.settings.borrow().bool("autoVideo");
        for (index, track) in tracks.iter().enumerate() { self.downloads.add(Task::Song { found: track.found(), wanted: track.url.is_none().then(|| track.wanted()), playlist, position: playlist.map(|_| index as i64), replace: None, with_video }); }
        self.toast(&trf("Download avviato: {}", &[&songs(tracks.len())]));
    }
    fn track_menu(self: &Rc<Self>, track: Track, x: f32, y: f32) {
        let one = track.clone(); let mut entries = vec![entry(icon!("play"), &tr("Riproduci"), move |app| app.play_tracks(&[one.clone()], Some(0), None))];
        let one = track.clone(); entries.push(entry(icon!("next"), &tr("Riproduci dopo"), move |app| { let songs = app.web_songs(&[one.clone()], false); if app.suggest(&songs) { return; } app.queue.borrow_mut().insert_next(songs); app.queue_changed(); app.toast_tr("Verrà riprodotta dopo questa"); }));
        let one = track.clone(); entries.push(entry(icon!("queue"), &tr("Aggiungi alla coda"), move |app| { let songs = app.web_songs(&[one.clone()], false); app.add_to_queue(songs); }));
        let one = track.clone(); entries.push(entry(icon!("plus"), &tr("Aggiungi a playlist"), move |app| { let ids = app.web_songs(&[one.clone()], false).iter().map(|song| song.id).collect(); app.choose_playlist(ids, None); }).more());
        entries.push(line());
        let one = track.clone(); entries.push(entry(icon!("library"), &tr("Salva nella libreria"), move |app| app.save_tracks(&[one.clone()])));
        let one = track.clone(); entries.push(entry(icon!("download"), &tr("Scarica sul PC"), move |app| app.download_tracks(&[one.clone()], None)));
        if !track.artist.is_empty() { let name = track.wanted().main_artist; entries.push(entry(icon!("user"), &tr("Vai all'artista"), move |app| app.open_web_artist(None, &name))); }
        if let Some(url) = track.url.clone() { entries.push(entry(icon!("globe"), &tr("Apri su YouTube"), move |_| open_link(&url))); }
        self.open_menu(&track.title.to_uppercase(), x, y, entries);
    }

    // ---------- playlists from Spotify and YouTube ----------
    fn import_view(self: &Rc<Self>) {
        let view = self.view().clone();
        if view.tracks.is_empty() { return; }
        let made = self.db.borrow().create_playlist(if view.title.is_empty() { "Playlist" } else { &view.title }, if view.spotify { &view.detail } else { "" }, None);
        let Some(playlist) = self.checked(made) else { return };
        if let Some(image) = view.image.clone() {
            let (covers, name, detail) = (self.paths.covers(), view.title.clone(), if view.spotify { view.detail.clone() } else { String::new() });
            self.background(move || files::save_cover(&covers, &sonus::net::get_bytes(&image, 8 << 20)?), move |app, cover| if let Ok(cover) = cover { let done = app.db.borrow().edit_playlist(playlist, &name, &detail, Some(&cover.to_string_lossy())); app.checked(done); app.refresh_playlists(); });
        }
        let stream = self.settings.borrow().bool("streamOnly");
        let ids: Vec<i64> = if stream { self.web_songs(&view.tracks, true).iter().map(|song| song.id).collect() } else { Vec::new() };
        if stream {
            let done = self.db.borrow_mut().add_to_playlist(playlist, &ids);
            self.checked(done);
            self.toast(&trf("Aggiunte: {}", &[&songs(ids.len())]));
        } else { self.download_tracks(&view.tracks, Some(playlist)); }
        self.refresh_playlists();
        if stream && ids.len() == view.tracks.len() && view.tracks.iter().any(|track| track.url.is_none()) { self.match_tracks(view.tracks, ids); }
        self.refresh_web();
    }
    /// Finds the right video of every imported song, slowly and in the background. What is not sure waits for the user.
    fn match_tracks(self: &Rc<Self>, tracks: Vec<Track>, ids: Vec<i64>) {
        if let Some(old) = self.web_state.import.borrow().as_ref() { old.stop.store(true, Ordering::Relaxed); }
        let stop = Arc::new(AtomicBool::new(false));
        let todo: Vec<(usize, Track)> = { let db = self.db.borrow(); tracks.iter().cloned().enumerate().filter(|(index, _)| db.song(ids[*index]).ok().flatten().is_some_and(|song| song.stream_target().is_some_and(|target| target.starts_with("ytsearch")))).collect() };
        let waiting: HashSet<usize> = todo.iter().map(|entry| entry.0).collect();
        *self.web_state.import.borrow_mut() = Some(Import { states: (0..tracks.len()).map(|index| if waiting.contains(&index) { Match::Waiting } else { Match::Sure }).collect(), choices: vec![Vec::new(); tracks.len()], tracks, ids, stop: stop.clone() });
        let youtube = self.youtube.clone();
        std::thread::spawn(move || for (index, track) in todo {
            // When YouTube asks to slow down the rest stays as it is: those songs are looked up when they are played
            if stop.load(Ordering::Relaxed) || !youtube.may_preload() { break; }
            let wanted = track.wanted();
            let found = youtube.search(&format!("{} audio", wanted.query()), 8).map(|found| matching::ranked(found.entries, &wanted));
            let stop = stop.clone();
            on_ui(move |app| if !stop.load(Ordering::Relaxed) { app.track_matched(index, found.unwrap_or_default()); });
            std::thread::sleep(std::time::Duration::from_millis(400));
        });
    }
    fn track_matched(self: &Rc<Self>, index: usize, found: Vec<(f64, Found)>) {
        let sure = found.first().is_some_and(|best| best.0 >= SURE);
        let state = if sure { Match::Sure } else if found.is_empty() { Match::Missing } else { Match::Doubtful };
        let best = found.first().map(|best| best.1.clone());
        { let mut import = self.web_state.import.borrow_mut(); let Some(import) = import.as_mut() else { return }; import.states[index] = state; import.choices[index] = found.into_iter().map(|found| found.1).collect(); }
        if sure && let Some(best) = best { self.use_match(index, &best); }
        self.show_match(index);
    }
    fn use_match(self: &Rc<Self>, index: usize, found: &Found) {
        let id = { let mut import = self.web_state.import.borrow_mut(); let Some(import) = import.as_mut() else { return }; import.states[index] = Match::Sure; import.ids[index] };
        let path = format!("{STREAM_PREFIX}{}", found.url);
        // Two imported songs can lead to the same video: the second keeps its search
        if self.db.borrow().song_by_path(&path).ok().flatten().is_none() { let done = self.db.borrow().set_path(id, &path, Some(&found.url)); self.checked(done); self.reload_song(id); }
        self.show_match(index);
    }
    fn show_match(&self, index: usize) {
        let track = self.view().tracks.get(index).cloned();
        if let Some(track) = track && index < self.web_state.items.row_count() { let item = self.web_item(index, &track); self.web_state.items.set_row_data(index, item); }
        self.import_progress();
    }
    fn import_progress(&self) {
        let (web, import) = (self.web(), self.web_state.import.borrow());
        let Some(import) = import.as_ref().filter(|import| import.tracks == self.view().tracks) else { web.set_progress(Default::default()); web.set_doubtful(0); return };
        let count = |state: Match| import.states.iter().filter(|other| **other == state).count();
        let (all, waiting) = (import.states.len(), count(Match::Waiting));
        web.set_doubtful(count(Match::Doubtful) as i32);
        web.set_progress(if waiting > 0 && self.youtube.may_preload() { trf("Importata. Cerco le versioni giuste: {} di {}", &[&(all - waiting).to_string(), &all.to_string()]) } else if count(Match::Doubtful) > 0 { trf("Importata. Da controllare: {}", &[&count(Match::Doubtful).to_string()]) } else { tr("Importata") }.into());
    }
    fn check_track(self: &Rc<Self>, index: usize) {
        let finder = self.ui.global::<Finder>();
        let import = self.web_state.import.borrow();
        let Some((track, choices)) = import.as_ref().and_then(|import| Some((import.tracks.get(index)?, import.choices.get(index)?))) else { return };
        self.web_state.checking.set(Some(index));
        finder.set_query(format!("{} {}", track.artist, track.title).into());
        self.show_choices(choices);
        finder.set_kind("match".into());
    }
    pub fn show_choices(&self, choices: &[Found]) {
        let finder = self.ui.global::<Finder>();
        finder.set_items(ModelRc::new(VecModel::from(choices.iter().map(|found| FoundItem { title: found.title.as_str().into(), detail: found.channel.as_str().into(), note: clock(found.duration).into(), picture: Default::default() }).collect::<Vec<_>>())));
        finder.set_chosen(-1);
        finder.set_note(if choices.is_empty() { tr("Nessun risultato") } else { String::new() }.into());
        self.finder_pictures(choices);
    }
    pub fn match_chosen(self: &Rc<Self>, found: &Found) {
        let Some(index) = self.web_state.checking.take() else { return };
        self.use_match(index, found);
        self.next_doubt(index + 1);
    }
    fn next_doubt(self: &Rc<Self>, from: usize) {
        let next = self.web_state.import.borrow().as_ref().and_then(|import| { let doubtful = |(index, state): (usize, &Match)| (*state == Match::Doubtful).then_some(index); import.states.iter().enumerate().skip(from).find_map(doubtful).or_else(|| import.states.iter().enumerate().find_map(doubtful)) });
        if let Some(index) = next { self.check_track(index); }
    }

    // ---------- discover ----------
    pub fn refresh_discover(self: &Rc<Self>, again: bool) {
        let (web, state) = (self.web(), &self.web_state);
        let file = self.paths.data.join("discover_cache_2.json");
        if !again && state.discover.borrow().is_empty() && let Some(found) = web::load(&file) { state.built.set(found.built_at); web.set_sections(self.shelves(&found.sections)); *state.discover.borrow_mut() = found.sections; }
        let old = sonus::db::now() - state.built.get() > 6.0 * 3600.0;
        if !again && !old { if web.get_sections().row_count() > 0 { web.set_sections(self.shelves(&state.discover.borrow())); } return; }
        if web.get_finding() { return; }
        web.set_finding(true);
        web.set_failure(Default::default());
        let songs = self.db.borrow().known_songs();
        let (songs, youtube) = (self.checked(songs).unwrap_or_default(), self.youtube.clone());
        self.background(move || { let found = web::discover(&web::profile(&songs), &youtube); if !found.sections.is_empty() { let _ = web::save(&file, &found); } found }, |app, found| {
            let web = app.web();
            web.set_finding(false);
            if found.sections.is_empty() { web.set_failure(tr("Controlla la connessione a internet e riprova").into()); return; }
            app.web_state.built.set(found.built_at);
            web.set_sections(app.shelves(&found.sections));
            *app.web_state.discover.borrow_mut() = found.sections;
        });
    }
    fn open_tile(self: &Rc<Self>, sections: Vec<Section>, place: usize, index: usize) {
        match sections.get(place).map(|section| &section.items) {
            Some(Items::Tracks(tracks)) => self.play_tracks(tracks, Some(index), Some(false)),
            Some(Items::Artists(artists)) => if let Some(artist) = artists.get(index) { self.open_web_artist(Some(artist.clone()), &artist.name); },
            Some(Items::Albums(albums)) => if let Some(album) = albums.get(index) { self.open_album(album.clone()); },
            None => {}
        }
    }
    fn open_view(self: &Rc<Self>, view: View, load: impl FnOnce(View) -> anyhow::Result<View> + Send + 'static) {
        if self.page() == "web" { let old = self.web_state.page.borrow().clone(); self.web_state.before.borrow_mut().push(old); } else { self.web_state.before.borrow_mut().clear(); }
        let turn = self.web_state.turn.get() + 1;
        self.web_state.turn.set(turn);
        *self.web_state.page.borrow_mut() = view.clone();
        if self.page() != "web" { self.go("web"); } else { self.refresh_web(); }
        self.web().set_busy(true);
        self.background(move || load(view), move |app, view| {
            if app.web_state.turn.get() != turn { return; }
            app.web().set_busy(false);
            match view { Ok(view) => *app.web_state.page.borrow_mut() = view, Err(error) => { sonus::log!("[Scopri] {error:#}"); app.web_state.page.borrow_mut().note = tr("Controlla la connessione a internet e riprova"); } }
            if app.page() == "web" { app.refresh_web(); }
        });
    }
    /// Back from an album to its artist, before leaving the page.
    pub fn web_back(self: &Rc<Self>) -> bool {
        if self.page() != "web" { return false; }
        let Some(old) = self.web_state.before.borrow_mut().pop() else { return false };
        self.web_state.turn.set(self.web_state.turn.get() + 1);
        self.web().set_busy(false);
        *self.web_state.page.borrow_mut() = old;
        self.refresh_web();
        true
    }
    pub fn open_web_artist(self: &Rc<Self>, artist: Option<Artist>, name: &str) {
        let name = name.to_owned();
        let view = View { kind: "ARTISTA", title: name.clone(), image: artist.as_ref().map(|artist| artist.image.clone()), round: true, header: true, note: tr("Cerco..."), ..Default::default() };
        self.open_view(view, move |mut view| {
            let artist = match artist { Some(artist) => artist, None => web::find_artist(&name)?.ok_or_else(|| anyhow::anyhow!("artista non trovato"))? };
            view.image = Some(artist.image.clone());
            (view.title, view.detail) = (artist.name.clone(), String::new());
            view.tracks = web::top_tracks(artist.id, 20)?;
            let mut albums: Vec<Album> = web::albums(&artist).unwrap_or_default().into_iter().map(|album| Album { artist: String::new(), ..album }).collect();
            albums.sort_by(|a, b| b.date.cmp(&a.date));
            view.more = vec![Section { title: "Album".into(), name: String::new(), items: Items::Albums(albums) }, Section { title: "Artisti simili".into(), name: String::new(), items: Items::Artists(web::similar(artist.id, 16).unwrap_or_default()) }].into_iter().filter(|section| !addresses(&section.items).is_empty()).collect();
            Ok(view)
        });
    }
    fn open_album(self: &Rc<Self>, album: Album) {
        let view = View { kind: "ALBUM", title: album.title.clone(), detail: [album.artist.as_str(), album.date.get(..4).unwrap_or("")].into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join(" · "), image: Some(album.image.clone()), header: true, note: tr("Cerco..."), ..Default::default() };
        self.open_view(view, move |mut view| { view.tracks = web::album_tracks(&album)?; Ok(view) });
    }

    // ---------- Ctrl+K ----------
    pub fn open_quick(self: &Rc<Self>) { let quick = self.ui.global::<Quick>(); quick.set_query(Default::default()); quick.set_open(true); self.quick_typed(); }
    fn quick_typed(self: &Rc<Self>) {
        let quick = self.ui.global::<Quick>();
        let query = quick.get_query().trim().to_lowercase();
        let has = |text: &str| query.split_whitespace().all(|word| text.to_lowercase().contains(word));
        let (mut shown, mut actions) = (Vec::new(), Vec::new());
        let mut add = |title: String, detail: String, picture: Image, icon: Image, round: bool, action: Do| { shown.push(QuickItem { title: title.into(), detail: detail.into(), picture, icon, round }); actions.push(action); };
        let songs = { let db = self.db.borrow(); if query.is_empty() { db.recently_played(5) } else { db.search(&query) } };
        let songs = self.checked(songs).unwrap_or_default();
        let mut artists: Vec<String> = Vec::new();
        if !query.is_empty() { for song in &songs { if !song.artist.is_empty() && has(&song.artist) && !artists.contains(&song.artist) { artists.push(song.artist.clone()); } } }
        for song in songs.iter().take(4) { add(song.title.clone(), song.artist.clone(), self.pictures.get(song.cover.as_deref(), 96), icon!("music"), false, Do::Song(song.id)); }
        if !query.is_empty() {
            for name in artists.into_iter().take(1) { add(name.clone(), tr("Artista"), Image::default(), icon!("user"), true, Do::Artist(name)); }
            for playlist in self.list_playlists().iter().filter(|(_, name)| has(name)).take(2) { add(playlist.1.clone(), tr("Playlist"), Image::default(), icon!("list"), false, Do::Playlist(playlist.0)); }
        }
        let commands: [(&str, Image, Do); 13] = [("Libreria", icon!("library"), Do::Page("library")), ("Preferiti", icon!("heart"), Do::Page("favorites")), ("In riproduzione", icon!("lyrics"), Do::Page("nowplaying")), ("Scopri", icon!("compass"), Do::Page("discover")), ("Statistiche", icon!("chart"), Do::Page("stats")), ("Stanze", icon!("room"), Do::Page("rooms")), ("Equalizzatore", icon!("sliders"), Do::Page("equalizer")), ("Impostazioni", icon!("settings"), Do::Page("settings")), ("Nuova playlist", icon!("plus"), Do::NewPlaylist), ("Importa file", icon!("folder"), Do::Import), ("Timer di spegnimento", icon!("moon"), Do::Mode("sleep")), ("Casuale", icon!("shuffle"), Do::Mode("shuffle")), ("Mini player", icon!("mini"), Do::Mode("mini"))];
        for (name, icon, action) in commands.into_iter().filter(|(name, ..)| !query.is_empty() && has(&tr(name))).take(3) { add(tr(name), tr("Vai"), Image::default(), icon, false, action); }
        if !query.is_empty() { add(trf("Cerca \"{}\" online", &[&query]), "YouTube".into(), Image::default(), icon!("globe"), false, Do::Online(quick.get_query().trim().to_owned())); }
        quick.set_items(ModelRc::new(VecModel::from(shown)));
        quick.set_chosen(0);
        *self.web_state.quick.borrow_mut() = actions;
    }
    fn close_quick(&self) { self.ui.global::<Quick>().set_open(false); self.focus(); }
    fn quick_run(self: &Rc<Self>, index: i32) {
        self.close_quick();
        let mut actions = self.web_state.quick.take();
        if index < 0 || index as usize >= actions.len() { return; }
        match actions.swap_remove(index as usize) {
            Do::Song(id) => { let song = self.db.borrow().song(id); if let Some(song) = self.checked(song).flatten() { self.play_songs(vec![song], Some(0), None); } }
            Do::Playlist(id) => self.open_playlist(id), Do::Artist(name) => self.open_artist(&name), Do::Page(page) => self.go(page), Do::Import => self.import_files(None), Do::NewPlaylist => self.new_playlist(Vec::new()),
            Do::Online(query) => self.search_for(&query),
            Do::Mode("shuffle") => self.toggle_shuffle(), Do::Mode("sleep") => self.ui.global::<crate::Player>().invoke_open_sleep(), Do::Mode(_) => self.ui.global::<crate::Player>().invoke_open_mini(),
        }
    }
    pub fn search_for(self: &Rc<Self>, query: &str) { self.web().set_query(query.into()); self.go("search"); self.search_online(); }

    pub(super) fn bind_web(self: &Rc<Self>) {
        let web = self.web();
        web.set_items(ModelRc::from(self.web_state.items.clone()));
        web.on_typed(self.hook(|app| app.search_typed()));
        web.on_search(self.hook(|app| app.search_online()));
        web.on_set_tab(self.hook1(|app, tab: i32| { app.web().set_tab(tab); if tab == 1 && app.web_state.search.borrow().tracks.is_empty() && !app.web().get_query().trim().is_empty() { app.search_online(); } else if tab == 0 { app.refresh_list(false); } }));
        web.on_play(self.hook1(|app, index: i32| { let (tracks, list) = (app.tracks(), app.view().header); let index = index as usize; if list { app.play_tracks(&tracks, Some(index), Some(false)); } else if let Some(track) = tracks.get(index) { app.play_tracks(std::slice::from_ref(track), Some(0), None); } }));
        web.on_menu(self.hook3(|app, index: i32, x, y| if let Some(track) = app.tracks().get(index as usize) { app.track_menu(track.clone(), x, y); }));
        web.on_add(self.hook1(|app, index: i32| if let Some(track) = app.tracks().get(index as usize) { app.save_tracks(std::slice::from_ref(track)); }));
        web.on_download(self.hook1(|app, index: i32| if let Some(track) = app.tracks().get(index as usize) { app.download_tracks(std::slice::from_ref(track), None); }));
        web.on_check(self.hook1(|app, index: i32| app.check_track(index as usize)));
        web.on_next_doubt(self.hook(|app| app.next_doubt(0)));
        web.on_play_all(self.hook1(|app, shuffle: bool| { let tracks = app.tracks(); app.play_tracks(&tracks, if shuffle { None } else { Some(0) }, Some(shuffle)); }));
        web.on_set_order(self.hook1(|app, order| app.set_order(order)));
        web.on_import(self.hook(|app| app.import_view()));
        web.on_refresh(self.hook(|app| app.refresh_discover(true)));
        web.on_tile(self.hook2(|app, place: i32, index: i32| { let sections = app.web_state.discover.borrow().clone(); app.open_tile(sections, place as usize, index as usize); }));
        web.on_more_tile(self.hook2(|app, place: i32, index: i32| { let sections = app.web_state.page.borrow().more.clone(); app.open_tile(sections, place as usize, index as usize); }));
        let app = Rc::downgrade(self);
        web.on_tile_menu(move |place, index, x, y| if let Some(app) = app.upgrade() { let track = match app.web_state.discover.borrow().get(place as usize).map(|section| &section.items) { Some(Items::Tracks(tracks)) => tracks.get(index as usize).cloned(), _ => None }; if let Some(track) = track { app.track_menu(track, x, y); } });
        let quick = self.ui.global::<Quick>();
        quick.on_typed(self.hook(|app| app.quick_typed()));
        quick.on_run(self.hook1(|app, index| app.quick_run(index)));
        quick.on_close(self.hook(|app| app.close_quick()));
    }
    /// The words typed in the search page, for its library half.
    pub fn typed_query(&self) -> String { self.web().get_query().trim().to_owned() }
    pub fn debug_web(&self) -> String { let web = self.web(); let import = self.web_state.import.borrow(); format!("tab={} busy={} items={} header={} note={} progress={} doubtful={} sections={} more={} finding={} library_hits={} matched={}", web.get_tab(), web.get_busy(), self.web_state.items.row_count(), web.get_title(), web.get_note(), web.get_progress(), web.get_doubtful(), web.get_sections().row_count(), web.get_more().row_count(), web.get_finding(), self.ui.global::<Songs>().get_count(), import.as_ref().map_or(0, |import| import.states.iter().filter(|state| **state == Match::Sure).count())) }
}
fn addresses(items: &Items) -> Vec<Option<&str>> { match items { Items::Tracks(list) => list.iter().map(|track| track.image.as_deref()).collect(), Items::Artists(list) => list.iter().map(|artist| Some(artist.image.as_str())).collect(), Items::Albums(list) => list.iter().map(|album| Some(album.image.as_str())).collect() } }
/// The middle square: video pictures are wide.
fn square(buffer: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let (width, height) = (buffer.width(), buffer.height());
    let side = width.min(height);
    if width == height { return buffer.clone(); }
    let (left, top) = ((width - side) / 2, (height - side) / 2);
    let mut result = slint::SharedPixelBuffer::new(side, side);
    let (from, to) = (buffer.as_slice(), result.make_mut_slice());
    for line in 0..side as usize { let start = (top as usize + line) * width as usize + left as usize; to[line * side as usize..(line + 1) * side as usize].copy_from_slice(&from[start..start + side as usize]); }
    result
}
/// Four threads fetch pictures, however many are asked for.
struct Pool(std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>);
impl Pool { fn send(&self, job: Box<dyn FnOnce() + Send>) { let _ = self.0.send(job); } }
thread_local! { static PICTURES: Pool = {
    let (sender, jobs) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let jobs = Arc::new(std::sync::Mutex::new(jobs));
    for _ in 0..4 { let jobs = jobs.clone(); std::thread::spawn(move || loop { let job = jobs.lock().unwrap_or_else(|error| error.into_inner()).recv(); match job { Ok(job) => job(), Err(_) => return } }); }
    Pool(sender)
}; }

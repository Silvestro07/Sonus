//! The song lists (library, favourites, recent, playlists, artists) and everything done from their menus.
use super::{App, menu::{self, entry, icon, line}, rows::Row, text::{self, spoken, tr, trf}};
use crate::{Nav, PlaylistItem, Songs};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use sonus::{db::{NewSong, Playlist, STREAM_PREFIX, Song}, downloads::{Finished, Task}, files, matching::Wanted, youtube::Found};
use std::{cell::{Cell, RefCell}, collections::HashSet, path::{Path, PathBuf}, rc::Rc};

/// Playlists that fill themselves. Negative ids, so they never meet the real ones.
const SMART: [(i64, &str); 4] = [(-2, "Le più ascoltate"), (-3, "Aggiunte di recente"), (-4, "Mai ascoltate"), (-5, "Da riscoprire")];

#[derive(Default)]
pub struct State {
    pub playlist: Cell<i64>, artist: RefCell<String>, all: RefCell<Vec<Row>>, anchor: Cell<usize>, sort: RefCell<(String, bool)>,
    playlists: Rc<VecModel<PlaylistItem>>, covers: RefCell<Vec<Option<String>>>, header_cover: RefCell<Option<String>>, known: RefCell<Vec<Playlist>>,
}

fn matches(song: &Song, words: &[String]) -> bool { let text = format!("{} {} {}", song.title, song.artist, song.album).to_lowercase(); words.iter().all(|word| text.contains(word)) }
pub fn show_in_folder(path: &str) { use std::os::windows::process::CommandExt; let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.replace('/', "\\"))).spawn(); }
/// Only web addresses: never lets a stored text start a program.
pub fn open_link(url: &str) { if url.starts_with("https://") || url.starts_with("http://") { let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn(); } }

impl App {
    pub fn is_list(&self) -> bool { matches!(self.page().as_str(), "library" | "favorites" | "recent" | "playlist" | "artist" | "search") }
    pub fn open_playlist(self: &Rc<Self>, id: i64) { self.list.playlist.set(id); self.go("playlist"); self.ui.global::<Nav>().set_playlist(id as i32); }
    pub fn open_artist(self: &Rc<Self>, name: &str) { *self.list.artist.borrow_mut() = name.to_owned(); self.go("artist"); }
    pub fn list_playlists(&self) -> Vec<(i64, String)> { self.list.known.borrow().iter().map(|playlist| (playlist.id, playlist.name.clone())).collect() }
    pub fn playlist_name(&self, id: i64) -> String { self.list.known.borrow().iter().find(|playlist| playlist.id == id).map(|playlist| playlist.name.clone()).unwrap_or_default() }
    pub fn playlist_songs(self: &Rc<Self>, id: i64) -> Vec<Song> {
        let db = self.db.borrow();
        let songs = match id { -2 => db.most_heard(100), -3 => db.recently_added(100), -4 => db.never_heard(), -5 => db.forgotten(), id => db.entries(id).map(|entries| entries.into_iter().map(|entry| entry.song).collect()) };
        self.checked(songs).unwrap_or_default()
    }

    // ---------- the page ----------
    pub fn refresh_list(self: &Rc<Self>, fresh: bool) {
        let (page, id) = (self.page(), self.list.playlist.get());
        let shown = self.ui.global::<Songs>();
        let row = |song: Song| Row { key: song.id, song };
        let read = { let db = self.db.borrow(); match page.as_str() {
            "favorites" => db.favorites(), "recent" => db.recently_played(100), "artist" => db.by_artist(&self.list.artist.borrow()), "library" => db.all_songs(), "search" => { let query = self.typed_query(); if query.is_empty() { Ok(Vec::new()) } else { db.search(&query) } } _ => Ok(Vec::new()) } };
        let rows: Vec<Row> = if page != "playlist" { self.checked(read).unwrap_or_default().into_iter().map(row).collect() }
            else if id < 0 { self.playlist_songs(id).into_iter().map(row).collect() }
            else { let entries = self.db.borrow().entries(id); self.checked(entries).unwrap_or_default().into_iter().map(|entry| Row { key: entry.id, song: entry.song }).collect() };
        let minutes = self.db.borrow().all_listened();
        self.rows.set_minutes(self.checked(minutes).unwrap_or_default());
        if fresh {
            shown.set_filter(Default::default());
            shown.set_scroll(0.0);
            *self.list.sort.borrow_mut() = Default::default();
            self.list.anchor.set(0);
        }
        let playlist = self.list.known.borrow().iter().find(|playlist| playlist.id == id).cloned().filter(|_| page == "playlist");
        let smart = page == "playlist" && id < 0;
        shown.set_kind(page.as_str().into());
        shown.set_smart(smart);
        shown.set_shared(playlist.as_ref().is_some_and(|playlist| playlist.shared));
        shown.set_title(match page.as_str() {
            "favorites" => tr("Preferiti"), "recent" => tr("Ascoltate di recente"), "artist" => self.list.artist.borrow().clone(), "library" => tr("Libreria"),
            _ if smart => SMART.iter().find(|smart| smart.0 == id).map(|smart| tr(smart.1)).unwrap_or_default(), _ => playlist.as_ref().map(|playlist| playlist.name.clone()).unwrap_or_default() }.into());
        let seconds: f64 = rows.iter().map(|row| row.song.duration).sum();
        let mut detail = format!("{} · {}", text::songs(rows.len()), spoken((seconds * 1000.0) as i64));
        if let Some(playlist) = playlist.as_ref().filter(|playlist| !playlist.description.is_empty()) { detail = format!("{} · {detail}", playlist.description); }
        shown.set_detail(detail.into());
        let cover = match page.as_str() { "playlist" | "artist" => playlist.and_then(|playlist| playlist.cover).filter(|cover| Path::new(cover).is_file()).or_else(|| rows.iter().find_map(|row| row.song.cover.clone())), _ => None };
        shown.set_picture(self.pictures.get(cover.as_deref(), 260));
        *self.list.header_cover.borrow_mut() = cover;
        let (title, words) = match page.as_str() {
            "library" => ("La tua libreria è vuota", "Importa i tuoi file, trascinali qui, oppure cerca una canzone"),
            "favorites" => ("Nessuna canzone preferita", "Premi il cuore accanto a una canzone per trovarla qui"),
            "recent" => ("Non hai ancora ascoltato niente", "Le ultime canzoni ascoltate compariranno qui"),
            _ => ("Nessuna canzone qui", if smart { "Questa playlist si riempie da sola mentre ascolti" } else { "Aggiungi canzoni dal loro menu, con il tasto destro" }),
        };
        shown.set_empty_title(tr(title).into());
        shown.set_empty_text(tr(words).into());
        *self.list.all.borrow_mut() = rows;
        self.arrange();
    }
    /// Filter and order, without reading the library again.
    fn arrange(self: &Rc<Self>) {
        let shown = self.ui.global::<Songs>();
        let words: Vec<String> = shown.get_filter().to_lowercase().split_whitespace().map(str::to_owned).collect();
        let mut rows: Vec<Row> = self.list.all.borrow().iter().filter(|row| matches(&row.song, &words)).cloned().collect();
        let (key, descending) = self.list.sort.borrow().clone();
        let minutes = if key == "minutes" { self.db.borrow().all_listened().unwrap_or_default() } else { Default::default() };
        match key.as_str() {
            "title" => rows.sort_by_cached_key(|row| row.song.title.to_lowercase()),
            "album" => rows.sort_by_cached_key(|row| (row.song.album.to_lowercase(), row.song.title.to_lowercase())),
            "artist" => rows.sort_by_cached_key(|row| (row.song.artist.to_lowercase(), row.song.title.to_lowercase())),
            "length" => rows.sort_by(|a, b| a.song.duration.total_cmp(&b.song.duration)),
            "minutes" => rows.sort_by_key(|row| minutes.get(&row.song.id).copied().unwrap_or(0)),
            _ => {}
        }
        if descending { rows.reverse(); }
        shown.set_sort(key.as_str().into());
        shown.set_descending(descending);
        shown.set_movable(self.page() == "playlist" && self.list.playlist.get() > 0 && key.is_empty() && words.is_empty());
        // With a filter that finds nothing the headers stay, so it can be changed
        shown.set_count(if words.is_empty() { rows.len() } else { rows.len().max(1) } as i32);
        shown.set_selected(0);
        self.rows.set(rows);
    }
    pub fn play_row(self: &Rc<Self>, index: usize) { self.play_songs(self.rows.songs(), Some(index), None); }
    fn click(self: &Rc<Self>, index: usize, control: bool, shift: bool) {
        let mut selected = self.rows.selected.borrow().clone();
        if shift { let anchor = self.list.anchor.get(); if !control { selected.clear(); } selected.extend(anchor.min(index)..=anchor.max(index)); }
        else { if control { if !selected.remove(&index) { selected.insert(index); } } else { selected = HashSet::from([index]); } self.list.anchor.set(index); }
        self.ui.global::<Songs>().set_selected(selected.len() as i32);
        self.rows.select(selected);
        self.focus();
    }
    pub fn select_all(&self) { let all: HashSet<usize> = (0..self.rows.row_count()).collect(); self.ui.global::<Songs>().set_selected(all.len() as i32); self.rows.select(all); }
    fn move_row(self: &Rc<Self>, from: usize, to: usize) {
        let mut rows = self.list.all.borrow().clone();
        if from >= rows.len() || to >= rows.len() { return; }
        let row = rows.remove(from);
        rows.insert(to, row);
        let saved = self.db.borrow_mut().order_entries(&rows.iter().map(|row| row.key).collect::<Vec<_>>());
        self.checked(saved);
        self.refresh_list(false);
    }
    /// A song got another title, cover, heart...: every place that shows it follows.
    pub fn song_changed(self: &Rc<Self>, song: &Song) {
        self.queue.borrow_mut().update(song);
        self.rows.update_song(song);
        self.queue_rows.update_song(song);
        for row in self.list.all.borrow_mut().iter_mut().filter(|row| row.song.id == song.id) { row.song = song.clone(); }
        if self.current().is_some_and(|current| current.id == song.id) { self.song_shown(); }
    }
    pub fn reload_song(self: &Rc<Self>, id: i64) { let song = self.db.borrow().song(id); if let Some(song) = self.checked(song).flatten() { self.song_changed(&song); } }

    // ---------- song menu ----------
    pub fn song_menu(self: &Rc<Self>, rows: Vec<Row>, playlist: Option<i64>, x: f32, y: f32) {
        let songs: Vec<Song> = rows.iter().map(|row| row.song.clone()).collect();
        let Some(first) = songs.first().cloned() else { return };
        let single = songs.len() == 1;
        let ids: Vec<i64> = songs.iter().map(|song| song.id).collect();
        let list = songs.clone(); let mut entries = vec![entry(icon!("play"), &tr("Riproduci"), move |app| app.play_songs(list.clone(), Some(0), None))];
        let list = songs.clone(); entries.push(entry(icon!("next"), &tr("Riproduci dopo"), move |app| { if app.suggest(&list) { return; } app.queue.borrow_mut().insert_next(list.clone()); app.queue_changed(); app.toast_tr("Verrà riprodotta dopo questa"); }));
        let list = songs.clone(); entries.push(entry(icon!("queue"), &tr("Aggiungi alla coda"), move |app| app.add_to_queue(list.clone())));
        let list = ids.clone(); entries.push(entry(icon!("plus"), &tr("Aggiungi a playlist"), move |app| app.choose_playlist(list.clone(), playlist)).more());
        let (favorite, list) = (songs.iter().all(|song| song.favorite), songs.clone());
        entries.push(entry(if favorite { icon!("heart") } else { icon!("heart-fill") }, &tr(if favorite { "Togli dai preferiti" } else { "Aggiungi ai preferiti" }), move |app| app.set_favorites(&list, !favorite)));
        entries.push(line());
        if songs.iter().any(|song| song.hidden) { let ids = ids.clone(); entries.push(entry(icon!("library"), &tr("Salva nella libreria"), move |app| { let done = app.db.borrow().unhide(&ids); app.checked(done); app.refresh_page(false); app.toast_tr("Salvata nella libreria"); })); }
        let streams: Vec<Song> = songs.iter().filter(|song| song.stream_target().is_some()).cloned().collect();
        if !streams.is_empty() { entries.push(entry(icon!("download"), &tr("Scarica sul PC"), move |app| app.download_songs(&streams))); }
        if single {
            let song = first.clone(); entries.push(entry(icon!("edit"), &tr("Modifica informazioni"), move |app| app.edit_song(&song)));
            if !first.artist.is_empty() { let name = first.artist.clone(); entries.push(entry(icon!("user"), &tr("Vai all'artista"), move |app| app.open_artist(&name))); }
            if first.stream_target().is_none() {
                let path = first.path.clone(); entries.push(entry(icon!("folder"), &tr("Mostra nella cartella"), move |_| show_in_folder(&path)));
                if first.url.is_some() { let song = first.clone(); entries.push(entry(icon!("cloud"), &tr("Solo streaming (elimina il file)"), move |app| app.ask_stream_only(&song))); }
            }
            if let Some(url) = first.url.clone() { entries.push(entry(icon!("globe"), &tr("Apri su YouTube"), move |_| open_link(&url))); }
        }
        if single { let song = first.clone(); entries.push(entry(icon!("cut"), &tr("Taglia"), move |app| app.open_cut(&song, None))); }
        let list = songs.clone(); entries.push(entry(icon!("layers"), &tr("Crea un mix"), move |app| app.open_mix(list.clone())));
        if single { let song = first.clone(); entries.push(entry(icon!("loop"), &tr("Loop A-B"), move |app| { if app.current().is_none_or(|now| now.id != song.id) { app.play_songs(vec![song.clone()], Some(0), None); } app.ui.global::<crate::Panel>().set_tab(1); if !app.ui.global::<crate::Player>().get_panel_open() { app.toggle_panel(None); } else { app.refresh_panel(); } })); }
        entries.push(line());
        if playlist.is_some_and(|id| id > 0) { let keys: Vec<i64> = rows.iter().map(|row| row.key).collect(); entries.push(entry(icon!("close"), &tr("Togli da questa playlist"), move |app| { let done = app.db.borrow().remove_entries(&keys); app.checked(done); app.refresh_playlists(); app.refresh_page(false); })); }
        entries.push(entry(icon!("trash"), &tr("Elimina dalla libreria"), move |app| app.delete_songs(songs.clone())).danger());
        let title = if single { first.title } else { text::songs(rows.len()) };
        self.open_menu(&title.to_uppercase(), x, y, entries);
    }
    pub fn add_to_queue(self: &Rc<Self>, songs: Vec<Song>) {
        if self.suggest(&songs) { return; }
        let empty = self.queue.borrow().items.is_empty();
        if empty { return self.play_songs(songs, Some(0), None); }
        self.queue.borrow_mut().append(songs);
        self.queue_changed();
        self.toast_tr("Aggiunta alla coda");
    }
    pub fn set_favorites(self: &Rc<Self>, songs: &[Song], favorite: bool) {
        for song in songs { let done = self.db.borrow().set_favorite(song.id, favorite); self.checked(done); self.reload_song(song.id); }
        if self.page() == "favorites" { self.refresh_page(false); }
    }
    pub fn download_songs(self: &Rc<Self>, songs: &[Song]) {
        let with_video = self.settings.borrow().bool("autoVideo");
        for song in songs {
            let wanted = song.url.is_none().then(|| Wanted { id: format!("stream-{}", song.id), title: song.title.clone(), artist: song.artist.clone(), main_artist: song.artist.clone(), album: song.album.clone(), duration: song.duration, image: None });
            let found = Found { title: song.title.clone(), channel: song.artist.clone(), duration: song.duration, url: song.url.clone().unwrap_or_default(), ..Default::default() };
            self.downloads.add(Task::Song { found, wanted, playlist: None, position: None, replace: Some(song.id), with_video });
        }
        self.toast(&trf("Download avviato: {}", &[&text::songs(songs.len())]));
    }
    fn edit_song(self: &Rc<Self>, song: &Song) {
        let (song, cover) = (song.clone(), song.cover.clone());
        let is_file = song.stream_target().is_none();
        self.open_dialog("song", &tr("Modifica informazioni"), |dialog| {
            dialog.set_a(song.title.as_str().into()); dialog.set_b(song.artist.as_str().into()); dialog.set_c(song.album.as_str().into());
            if let Some(buffer) = cover.as_deref().and_then(|cover| super::pictures::decode(cover, 400)) { dialog.set_picture(slint::Image::from_rgba8(buffer)); }
            dialog.set_option_shown(is_file && song.path.to_lowercase().ends_with(".mp3")); dialog.set_option(true);
            if is_file { dialog.set_note(song.path.as_str().into()); }
        }, { let song = song.clone(); move |app, dialog| {
            let (title, artist, album) = (dialog.get_a().trim().to_owned(), dialog.get_b().trim().to_owned(), dialog.get_c().trim().to_owned());
            if title.is_empty() { return app.toast_tr("Il titolo non può essere vuoto"); }
            let cover = app.dialog_picture.borrow().clone().unwrap_or_else(|| song.cover.clone());
            let done = app.db.borrow().edit_song(song.id, &title, &artist, &album, cover.as_deref());
            app.checked(done);
            app.reload_song(song.id);
            if dialog.get_option() && dialog.get_option_shown() {
                let path = song.path.clone();
                app.background(move || files::write_tags(Path::new(&path), &title, &artist, &album, cover.as_deref().map(Path::new)), |app, written| if written.is_err() { app.toast_tr("Salvato, ma il file non si può modificare adesso") });
            }
        } });
    }
    fn ask_stream_only(self: &Rc<Self>, song: &Song) {
        let song = song.clone();
        self.confirm(&tr("Solo streaming"), &trf("Il file di \"{}\" andrà nel Cestino e la canzone si ascolterà da internet. Playlist, loop e minuti restano.", &[&song.title]), &tr("Elimina il file"), true, move |app| {
            let Some(url) = song.url.clone() else { return };
            let path = format!("{STREAM_PREFIX}{url}");
            if app.current().is_some_and(|current| current.id == song.id) { app.pause(); app.playback.waiting.set(true); app.engine.borrow_mut().unload(); }
            let duplicate = app.db.borrow().song_by_path(&path).ok().flatten().filter(|other| other.id != song.id);
            if let Some(other) = duplicate { let done = app.db.borrow_mut().merge_song(other.id, song.id); app.checked(done); }
            let done = app.db.borrow().set_audio(song.id, &path, "stream", None, 0.0);
            if app.checked(done).is_none() { return; }
            let file = song.path.clone();
            app.background(move || trash::delete(&file).is_ok(), |app, gone| app.toast_tr(if gone { "Ora è solo in streaming" } else { "Ora è in streaming, ma il file è rimasto dov'era" }));
            app.reload_song(song.id);
        });
    }
    pub fn delete_songs(self: &Rc<Self>, songs: Vec<Song>) {
        if songs.is_empty() { return; }
        let title = if songs.len() == 1 { trf("Eliminare \"{}\"?", &[&songs[0].title]) } else { trf("Eliminare {}?", &[&text::songs(songs.len())]) };
        self.confirm(&title, &tr("Verranno tolte anche dalle playlist. I file audio vanno nel Cestino di Windows."), &tr("Elimina"), true, move |app| {
            let ids: Vec<i64> = songs.iter().map(|song| song.id).collect();
            app.save_listened(true);
            let playing = app.playback.playing.get();
            let current_gone = app.queue.borrow_mut().forget(&ids);
            if current_gone { app.engine.borrow_mut().unload(); if app.current().is_some() { app.play_current(0.0, playing, 0.0); } else { app.stop(); } }
            let done = app.db.borrow_mut().delete_songs(&ids);
            if app.checked(done).is_none() { return; }
            let music = app.download_options().music;
            let mut old: Vec<PathBuf> = songs.iter().filter(|song| song.stream_target().is_none()).map(|song| PathBuf::from(&song.path)).collect();
            // A video chosen by the user from another folder is never touched
            old.extend(songs.iter().filter_map(|song| song.video_path.as_ref()).map(PathBuf::from).filter(|path| path.starts_with(&music)));
            let count = songs.len();
            app.background(move || old.iter().filter(|path| path.exists() && trash::delete(path).is_err()).count(), move |app, failed| app.toast(&if failed == 0 { trf("Eliminate: {}", &[&text::songs(count)]) } else { trf("{} file non sono andati nel Cestino: sono rimasti dov'erano", &[&failed.to_string()]) }));
            app.queue_changed();
            app.refresh_playlists();
            app.refresh_page(false);
        });
    }

    // ---------- playlists ----------
    pub fn refresh_playlists(self: &Rc<Self>) {
        let playlists = self.db.borrow().playlists();
        let playlists = self.checked(playlists).unwrap_or_default();
        let looks = self.db.borrow().playlist_looks().unwrap_or_default();
        let mut covers = Vec::new();
        let mut items: Vec<PlaylistItem> = playlists.iter().map(|playlist| {
            let cover = playlist.cover.clone().filter(|cover| Path::new(cover).is_file()).or_else(|| looks.get(&playlist.id).and_then(|look| look.0.clone()));
            let item = PlaylistItem { id: playlist.id as i32, name: playlist.name.as_str().into(), detail: text::songs(playlist.song_count as usize).into(), picture: self.pictures.get(cover.as_deref(), 96), shared: playlist.shared, smart: false };
            covers.push(cover);
            item
        }).collect();
        items.extend(SMART.iter().map(|(id, name)| PlaylistItem { id: *id as i32, name: tr(name).into(), detail: tr("Si aggiorna da sola").into(), picture: Default::default(), shared: false, smart: true }));
        *self.list.covers.borrow_mut() = covers;
        *self.list.known.borrow_mut() = playlists;
        self.list.playlists.set_vec(items);
    }
    pub(super) fn lists_picture_ready(&self, path: &str) {
        let places: Vec<usize> = self.list.covers.borrow().iter().enumerate().filter(|(_, cover)| cover.as_deref() == Some(path)).map(|(index, _)| index).collect();
        for index in places { if let Some(mut item) = self.list.playlists.row_data(index) { item.picture = self.pictures.get(Some(path), 96); self.list.playlists.set_row_data(index, item); } }
        if self.list.header_cover.borrow().as_deref() == Some(path) { self.ui.global::<Songs>().set_picture(self.pictures.get(Some(path), 260)); }
    }
    pub fn new_playlist(self: &Rc<Self>, songs: Vec<i64>) {
        self.open_dialog("playlist", &tr("Nuova playlist"), |_| {}, move |app, dialog| {
            let name = dialog.get_a().trim().to_owned();
            let name = if name.is_empty() { tr("Nuova playlist") } else { name };
            let cover = app.dialog_picture.borrow().clone().flatten();
            let made = app.db.borrow().create_playlist(&name, dialog.get_b().trim(), cover.as_deref());
            let Some(id) = app.checked(made) else { return };
            if songs.is_empty() { app.refresh_playlists(); app.open_playlist(id); } else { app.put_in_playlist(id, &songs); }
        });
    }
    fn edit_playlist(self: &Rc<Self>, id: i64) {
        let Some(playlist) = self.list.known.borrow().iter().find(|playlist| playlist.id == id).cloned() else { return };
        self.open_dialog("playlist", &tr("Modifica playlist"), |dialog| {
            dialog.set_a(playlist.name.as_str().into()); dialog.set_b(playlist.description.as_str().into());
            if let Some(buffer) = playlist.cover.as_deref().and_then(|cover| super::pictures::decode(cover, 400)) { dialog.set_picture(slint::Image::from_rgba8(buffer)); }
        }, { let playlist = playlist.clone(); move |app, dialog| {
            let name = dialog.get_a().trim().to_owned();
            let cover = app.dialog_picture.borrow().clone().unwrap_or_else(|| playlist.cover.clone());
            let done = app.db.borrow().edit_playlist(id, if name.is_empty() { &playlist.name } else { &name }, dialog.get_b().trim(), cover.as_deref());
            app.checked(done);
            app.refresh_playlists();
            app.refresh_page(false);
        } });
    }
    fn delete_playlist(self: &Rc<Self>, id: i64) {
        self.confirm(&trf("Eliminare la playlist \"{}\"?", &[&self.playlist_name(id)]), &tr("Le canzoni restano nella libreria."), &tr("Elimina"), true, move |app| {
            let done = app.db.borrow().delete_playlist(id);
            app.checked(done);
            app.refresh_playlists();
            if app.page() == "playlist" && app.list.playlist.get() == id { app.show("library"); }
        });
    }
    pub fn put_in_playlist(self: &Rc<Self>, id: i64, songs: &[i64]) {
        let done = self.db.borrow().unhide(songs); self.checked(done);
        let done = self.db.borrow_mut().add_to_playlist(id, songs);
        if self.checked(done).is_none() { return; }
        self.refresh_playlists();
        if self.page() == "playlist" { self.refresh_page(false); }
        self.toast(&trf("Aggiunta a {}", &[&self.playlist_name(id)]));
    }
    pub fn add_to_playlist(self: &Rc<Self>, id: i64, songs: Vec<i64>) {
        let known: HashSet<i64> = self.playlist_songs(id).iter().map(|song| song.id).collect();
        let new: Vec<i64> = songs.iter().copied().filter(|song| !known.contains(song)).collect();
        if new.len() == songs.len() { return self.put_in_playlist(id, &songs); }
        let again = songs.len() - new.len();
        if !new.is_empty() { self.put_in_playlist(id, &new); }
        self.confirm(&tr("Già nella playlist"), &trf("{} già presenti in questa playlist. Aggiungerle un'altra volta?", &[&text::songs(again)]), &tr("Aggiungi di nuovo"), false, move |app| app.put_in_playlist(id, &songs.iter().copied().filter(|song| known.contains(song)).collect::<Vec<_>>()));
    }
    pub fn choose_playlist(self: &Rc<Self>, songs: Vec<i64>, except: Option<i64>) {
        let list = songs.clone();
        let mut entries = vec![entry(icon!("plus"), &tr("Nuova playlist"), move |app| app.new_playlist(list.clone())), line()];
        for playlist in self.list.known.borrow().iter().filter(|playlist| Some(playlist.id) != except) { let (id, songs) = (playlist.id, songs.clone()); entries.push(entry(icon!("list"), &playlist.name, move |app| app.add_to_playlist(id, songs.clone()))); }
        let (x, y) = self.menu_place.get();
        self.open_menu(&tr("AGGIUNGI A PLAYLIST"), x, y, entries);
    }
    fn playlist_menu(self: &Rc<Self>, id: i64, x: f32, y: f32) {
        let mut entries = vec![
            entry(icon!("play"), &tr("Riproduci"), move |app| app.play_songs(app.playlist_songs(id), Some(0), Some(false))),
            entry(icon!("shuffle"), &tr("Riproduci in casuale"), move |app| app.play_songs(app.playlist_songs(id), None, Some(true))),
            entry(icon!("queue"), &tr("Aggiungi alla coda"), move |app| app.add_to_queue(app.playlist_songs(id))),
        ];
        if id > 0 {
            let place = self.list.known.borrow().iter().position(|playlist| playlist.id == id).unwrap_or(0);
            let count = self.list.known.borrow().len();
            entries.push(line());
            entries.push(entry(icon!("edit"), &tr("Modifica dettagli"), move |app| app.edit_playlist(id)));
            entries.push(entry(icon!("folder"), &tr("Importa file qui"), move |app| app.import_files(Some(id))));
            let shared = self.list.known.borrow().iter().any(|playlist| playlist.id == id && playlist.shared);
            entries.push(entry(icon!("share"), &tr(if shared { "Copia il link" } else { "Condividi" }), move |app| app.share_playlist(id)));
            if shared { entries.push(entry(icon!("close"), &tr("Smetti di condividere"), move |app| app.stop_sharing(id))); }
            if place > 0 { entries.push(entry(icon!("up"), &tr("Sposta su"), move |app| app.move_playlist(place, place - 1))); }
            if place + 1 < count { entries.push(entry(icon!("down"), &tr("Sposta giù"), move |app| app.move_playlist(place, place + 1))); }
            entries.push(line());
            entries.push(entry(icon!("trash"), &tr("Elimina playlist"), move |app| app.delete_playlist(id)).danger());
        }
        self.open_menu(&self.playlist_name(id).to_uppercase(), x, y, entries);
    }
    fn move_playlist(self: &Rc<Self>, from: usize, to: usize) {
        let mut ids: Vec<i64> = self.list.known.borrow().iter().map(|playlist| playlist.id).collect();
        if from >= ids.len() || to >= ids.len() { return; }
        let id = ids.remove(from);
        ids.insert(to, id);
        let done = self.db.borrow_mut().order_playlists(&ids);
        self.checked(done);
        self.refresh_playlists();
    }

    // ---------- files coming in ----------
    pub fn import_files(self: &Rc<Self>, playlist: Option<i64>) {
        let window = self.ui.window().window_handle();
        let dialog = rfd::FileDialog::new().set_parent(&window).add_filter("Audio", files::AUDIO_EXTENSIONS);
        self.background(move || dialog.pick_files().unwrap_or_default(), move |app, paths| app.import_paths(paths, playlist));
    }
    pub fn import_folder(self: &Rc<Self>, playlist: Option<i64>) {
        let window = self.ui.window().window_handle();
        let dialog = rfd::FileDialog::new().set_parent(&window);
        self.background(move || dialog.pick_folder().into_iter().collect::<Vec<_>>(), move |app, paths| app.import_paths(paths, playlist));
    }
    pub fn import_paths(self: &Rc<Self>, paths: Vec<PathBuf>, playlist: Option<i64>) {
        if paths.is_empty() { return; }
        self.toast_tr("Importazione in corso...");
        let (covers, music, copy) = (self.paths.covers(), self.download_options().music, self.settings.borrow().bool("copyImported"));
        self.background(move || files::read_for_import(&paths, &covers, copy.then_some(&*music)), move |app, found| {
            let mut ids = Vec::new();
            for (path, tags) in &found {
                let path = path.to_string_lossy();
                let cover = tags.cover.as_ref().map(|cover| cover.to_string_lossy().into_owned());
                let added = app.db.borrow().add_song(&NewSong { path: &path, title: &tags.title, artist: &tags.artist, album: &tags.album, duration: tags.duration, cover: cover.as_deref(), source: "local", url: None, hidden: false });
                ids.extend(app.checked(added));
            }
            if let Some(playlist) = playlist.filter(|_| !ids.is_empty()) { app.put_in_playlist(playlist, &ids); }
            app.refresh_page(false);
            app.toast(&if ids.is_empty() { tr("Nessun file audio trovato") } else { trf("Importate: {}", &[&text::songs(ids.len())]) });
        });
    }
    pub fn download_changed(self: &Rc<Self>, finished: Option<Finished>) {
        self.ui.global::<Nav>().set_downloads(self.downloads.active() as i32);
        if self.page() == "downloads" { self.refresh_jobs(); }
        match finished {
            None => {}
            Some(Finished::Video { song, path, url }) => { let done = self.db.borrow().set_video(song, Some(&path.to_string_lossy()), Some(&url)); self.checked(done); self.reload_song(song); }
            Some(Finished::Song { path, title, artist, album, duration, cover, url, video, task }) => {
                let Task::Song { playlist, position: _, replace, .. } = task else { return };
                let path = path.to_string_lossy().into_owned();
                let cover = cover.map(|cover| cover.to_string_lossy().into_owned());
                let old = { let db = self.db.borrow(); replace.and_then(|id| db.song(id).ok().flatten()).filter(|song| song.stream_target().is_some()).or_else(|| db.song_by_path(&format!("{STREAM_PREFIX}{url}")).ok().flatten()) };
                let id = if let Some(old) = old {
                    let duplicate = self.db.borrow().song_by_path(&path).ok().flatten().filter(|other| other.id != old.id);
                    if let Some(other) = duplicate { let done = self.db.borrow_mut().merge_song(other.id, old.id); self.checked(done); }
                    let db = self.db.borrow();
                    let done = db.set_audio(old.id, &path, "youtube", Some(&url), duration).and_then(|()| if old.hidden { db.edit_song(old.id, &title, &artist, &album, old.cover.as_deref().or(cover.as_deref())) } else if old.cover.is_none() { db.edit_song(old.id, &old.title, &old.artist, &old.album, cover.as_deref()) } else { Ok(()) });
                    self.checked(done);
                    old.id
                } else {
                    let added = self.db.borrow().add_song(&NewSong { path: &path, title: &title, artist: &artist, album: &album, duration, cover: cover.as_deref(), source: "youtube", url: Some(&url), hidden: false });
                    match self.checked(added) { Some(id) => id, None => return }
                };
                if let Some(video) = video { let done = self.db.borrow().set_video(id, Some(&video.to_string_lossy()), Some(&url)); self.checked(done); }
                self.reload_song(id);
                if let Some(playlist) = playlist { self.put_in_playlist(playlist, &[id]); }
                if self.is_list() || self.page() == "home" { self.refresh_page(false); }
                self.toast(&trf("Scaricata: {}", &[&title]));
            }
        }
    }

    pub(super) fn bind_lists(self: &Rc<Self>) {
        let nav = self.ui.global::<Nav>();
        nav.set_playlists(ModelRc::from(self.list.playlists.clone()));
        nav.on_open_playlist(self.hook1(|app, id: i32| app.open_playlist(id as i64)));
        nav.on_playlist_menu(self.hook3(|app, id: i32, x, y| app.playlist_menu(id as i64, x, y)));
        nav.on_new_playlist(self.hook(|app| app.new_playlist(Vec::new())));
        let songs = self.ui.global::<Songs>();
        songs.on_play(self.hook1(|app, index: i32| app.play_row(index as usize)));
        songs.on_click({ let app = Rc::downgrade(self); move |index, control, shift| if let Some(app) = app.upgrade() { app.click(index as usize, control, shift); } });
        songs.on_menu(self.hook3(|app, index: i32, x, y| {
            if !app.rows.selected.borrow().contains(&(index as usize)) { app.click(index as usize, false, false); }
            let playlist = (app.page() == "playlist").then(|| app.list.playlist.get());
            app.song_menu(app.rows.chosen(), playlist, x, y);
        }));
        songs.on_favorite(self.hook1(|app, index: i32| if let Some(row) = app.rows.row(index as usize) { let favorite = !row.song.favorite; app.set_favorites(&[row.song], favorite); }));
        songs.on_play_all(self.hook1(|app, shuffle: bool| app.play_songs(app.rows.songs(), if shuffle { None } else { Some(0) }, Some(shuffle))));
        songs.on_sort_by(self.hook1(|app, key: slint::SharedString| {
            { let mut sort = app.list.sort.borrow_mut(); *sort = if sort.0 != key.as_str() { (key.to_string(), key == "minutes") } else if sort.1 == (key == "minutes") { (key.to_string(), !sort.1) } else { Default::default() }; }
            app.arrange();
        }));
        songs.on_filter_changed(self.hook1(|app, _| app.arrange()));
        songs.on_move(self.hook2(|app, from: i32, to: i32| app.move_row(from as usize, to as usize)));
        songs.on_import_files(self.hook(|app| { let playlist = (app.page() == "playlist").then(|| app.list.playlist.get()); app.import_files(playlist); }));
        songs.on_header_menu(self.hook2(|app, x, y| {
            if app.page() == "playlist" { return app.playlist_menu(app.list.playlist.get(), x, y); }
            app.open_menu("", x, y, vec![
                entry(icon!("folder"), &tr("Importa una cartella"), |app| app.import_folder(None)),
                entry(icon!("queue"), &tr("Aggiungi tutto alla coda"), |app| app.add_to_queue(app.rows.songs())),
                entry(icon!("check"), &tr("Seleziona tutto"), |app| app.select_all()),
                menu::line(),
                entry(icon!("user"), &tr("Ordina per artista"), |app| { *app.list.sort.borrow_mut() = ("artist".into(), false); app.arrange(); }),
            ]);
        }));
    }
}

//! The first page: how much, what and whom you listen to.
use super::{App, rows::Row, text::{english, spoken, tr, trf}};
use crate::{DayItem, Home, RankItem, TileItem};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use sonus::{db::Song, stats::{Period, Ranked}};
use std::{cell::RefCell, rc::Rc};

#[derive(Default)]
pub struct State { recent: RefCell<Vec<Song>>, tiles: Rc<VecModel<TileItem>>, songs: Rc<VecModel<RankItem>>, artists: Rc<VecModel<RankItem>>, covers: RefCell<[Vec<Option<String>>; 3]> }

pub fn weekday(number: i64) -> &'static str {
    let names = if english() { ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"] } else { ["DOM", "LUN", "MAR", "MER", "GIO", "VEN", "SAB"] };
    names[number.rem_euclid(7) as usize]
}
pub fn month(number: i64) -> &'static str {
    let names = if english() { ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"] } else { ["GEN", "FEB", "MAR", "APR", "MAG", "GIU", "LUG", "AGO", "SET", "OTT", "NOV", "DIC"] };
    names[(number - 1).rem_euclid(12) as usize]
}
pub fn period(index: i32) -> Period { match index { 0 => Period::Week, 1 => Period::Month, 2 => Period::Year, _ => Period::All } }

impl App {
    pub fn days(self: &Rc<Self>, index: i32) -> Vec<DayItem> {
        let (months, count) = match index { 0 => (false, 7), 1 => (false, 30), _ => (true, 12) };
        let days = self.checked(self.db.borrow().activity(months, count)).unwrap_or_default();
        let most = days.iter().map(|day| day.listened_ms).max().unwrap_or(0).max(1);
        let last = days.len().saturating_sub(1);
        days.iter().enumerate().map(|(index, day)| DayItem {
            label: if months { month(day.month).into() } else if count == 7 { weekday(day.weekday).into() } else if (last - index) % 5 == 0 { day.day.to_string().into() } else { Default::default() },
            value: spoken(day.listened_ms).into(), share: day.listened_ms as f32 / most as f32, today: index == last,
        }).collect()
    }
    /// Turns a ranking into rows; the covers come from the library.
    pub fn ranking(&self, ranked: &[Ranked], artists: bool) -> (Vec<RankItem>, Vec<Option<String>>) {
        let most = ranked.first().map_or(1, |first| first.listened_ms).max(1);
        ranked.iter().map(|entry| {
            let song = if artists { self.db.borrow().by_artist(&entry.name).ok().and_then(|songs| songs.into_iter().find(|song| song.cover.is_some())) } else { entry.song_id.and_then(|id| self.db.borrow().song(id).ok().flatten()) };
            let cover = song.and_then(|song| song.cover);
            (RankItem { id: entry.song_id.unwrap_or(-1) as i32, title: entry.name.as_str().into(), subtitle: if artists { Default::default() } else { entry.artist.as_str().into() }, value: spoken(entry.listened_ms).into(),
                share: entry.listened_ms as f32 / most as f32, picture: self.pictures.get(cover.as_deref(), 96), estimated: entry.estimated }, cover)
        }).unzip()
    }
    pub fn refresh_home(self: &Rc<Self>) {
        let home = self.ui.global::<Home>();
        let hour = self.db.borrow().local_hour();
        let greeting = tr(if (5..13).contains(&hour) { "Buongiorno" } else if (13..18).contains(&hour) { "Buon pomeriggio" } else { "Buonasera" });
        let name = self.settings.borrow().text("profileName").trim().to_owned();
        home.set_greeting(if name.is_empty() { greeting.into() } else { format!("{greeting}, {name}").into() });
        let index = home.get_period();
        let totals = self.checked(self.db.borrow().totals(period(index))).unwrap_or_default();
        home.set_total(spoken(totals.listened_ms).into());
        home.set_total_detail(trf("{} canzoni · {} artisti", &[&totals.songs.to_string(), &totals.artists.to_string()]).into());
        home.set_days(ModelRc::new(VecModel::from(self.days(index))));
        let songs = self.checked(self.db.borrow().top_songs(period(index), 5)).unwrap_or_default();
        let artists = self.checked(self.db.borrow().top_artists(period(index), 5)).unwrap_or_default();
        let (songs, song_covers) = self.ranking(&songs, false);
        let (artists, artist_covers) = self.ranking(&artists, true);
        self.home.songs.set_vec(songs);
        self.home.artists.set_vec(artists);
        let mut recent = self.checked(self.db.borrow().recently_played(16)).unwrap_or_default();
        if recent.is_empty() { recent = self.checked(self.db.borrow().recently_added(16)).unwrap_or_default(); }
        self.home.tiles.set_vec(recent.iter().map(|song| TileItem { id: song.id as i32, title: song.title.as_str().into(), subtitle: song.artist.as_str().into(), picture: self.pictures.get(song.cover.as_deref(), 260) }).collect::<Vec<_>>());
        *self.home.covers.borrow_mut() = [song_covers, artist_covers, recent.iter().map(|song| song.cover.clone()).collect()];
        *self.home.recent.borrow_mut() = recent;
    }
    pub(super) fn home_picture_ready(&self, path: &str) {
        let covers = self.home.covers.borrow();
        let places = |list: usize| covers[list].iter().enumerate().filter(|(_, cover)| cover.as_deref() == Some(path)).map(|(index, _)| index);
        for (list, model) in [(0, &self.home.songs), (1, &self.home.artists)] { for index in places(list) { if let Some(mut row) = model.row_data(index) { row.picture = self.pictures.get(Some(path), 96); model.set_row_data(index, row); } } }
        for index in places(2) { if let Some(mut tile) = self.home.tiles.row_data(index) { tile.picture = self.pictures.get(Some(path), 260); self.home.tiles.set_row_data(index, tile); } }
    }
    pub(super) fn bind_home(self: &Rc<Self>) {
        let home = self.ui.global::<Home>();
        home.set_recent(ModelRc::from(self.home.tiles.clone()));
        home.set_songs(ModelRc::from(self.home.songs.clone()));
        home.set_artists(ModelRc::from(self.home.artists.clone()));
        home.on_period_changed(self.hook1(|app, _| app.refresh_home()));
        home.on_play_song(self.hook1(|app, id: i32| match app.checked(app.db.borrow().song(id as i64)).flatten() { Some(song) => app.play_songs(vec![song], None, None), None => app.toast_tr("Questa canzone non è più nella libreria") }));
        home.on_open_artist(self.hook1(|app, name: slint::SharedString| app.open_artist(&name)));
        home.on_play_recent(self.hook1(|app, index: i32| { let songs = app.home.recent.borrow().clone(); app.play_songs(songs, Some(index as usize), None); }));
        home.on_recent_menu(self.hook3(|app, index: i32, x, y| { let song = app.home.recent.borrow().get(index as usize).cloned(); if let Some(song) = song { app.song_menu(vec![Row { key: song.id, song }], None, x, y); } }));
    }
}

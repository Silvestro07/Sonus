//! A list of songs for the interface: only the rows on screen are ever turned into pictures and texts.
use super::{pictures::Pictures, text};
use crate::SongItem;
use slint::{Model, ModelNotify, ModelTracker};
use sonus::db::Song;
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, rc::Rc};

#[derive(Clone, Debug, Default)]
pub struct Row { pub key: i64, pub song: Song }

pub struct Rows { rows: RefCell<Vec<Row>>, pub selected: RefCell<HashSet<usize>>, current: Cell<Option<i64>>, by_key: bool, minutes: RefCell<HashMap<i64, i64>>, pictures: Rc<Pictures>, notify: ModelNotify }

impl Rows {
    /// `by_key`: the playing song is recognised by its place in the queue instead of its id.
    pub fn new(pictures: Rc<Pictures>, by_key: bool) -> Rc<Self> { Rc::new(Self { rows: RefCell::default(), selected: RefCell::default(), current: Cell::new(None), by_key, minutes: RefCell::default(), pictures, notify: ModelNotify::default() }) }
    pub fn set(&self, rows: Vec<Row>) { *self.rows.borrow_mut() = rows; self.selected.borrow_mut().clear(); self.notify.reset(); }
    pub fn set_minutes(&self, minutes: HashMap<i64, i64>) { *self.minutes.borrow_mut() = minutes; }
    pub fn set_current(&self, current: Option<i64>) {
        let old = self.current.replace(current);
        if old == current { return; }
        self.changed(|row| { let key = if self.by_key { row.key } else { row.song.id }; Some(key) == old || Some(key) == current });
    }
    fn changed(&self, wanted: impl Fn(&Row) -> bool) {
        let indexes: Vec<usize> = self.rows.borrow().iter().enumerate().filter(|(_, row)| wanted(row)).map(|(index, _)| index).collect();
        for index in indexes { self.notify.row_changed(index); }
    }
    pub fn update_song(&self, song: &Song) { for row in self.rows.borrow_mut().iter_mut().filter(|row| row.song.id == song.id) { row.song = song.clone(); } self.changed(|row| row.song.id == song.id); }
    pub fn add_minutes(&self, song: i64, milliseconds: i64) { *self.minutes.borrow_mut().entry(song).or_default() += milliseconds; self.changed(|row| row.song.id == song); }
    pub fn picture_ready(&self, path: &str) { self.changed(|row| row.song.cover.as_deref() == Some(path)); }
    pub fn select(&self, indexes: HashSet<usize>) { let old = self.selected.replace(indexes); let new = self.selected.borrow().clone(); for index in old.symmetric_difference(&new) { if *index < self.row_count() { self.notify.row_changed(*index); } } }
    pub fn all(&self) -> Vec<Row> { self.rows.borrow().clone() }
    pub fn songs(&self) -> Vec<Song> { self.rows.borrow().iter().map(|row| row.song.clone()).collect() }
    pub fn row(&self, index: usize) -> Option<Row> { self.rows.borrow().get(index).cloned() }
    pub fn chosen(&self) -> Vec<Row> { let selected = self.selected.borrow(); self.rows.borrow().iter().enumerate().filter(|(index, _)| selected.contains(index)).map(|(_, row)| row.clone()).collect() }
}

impl Model for Rows {
    type Data = SongItem;
    fn row_count(&self) -> usize { self.rows.borrow().len() }
    fn row_data(&self, index: usize) -> Option<SongItem> {
        let rows = self.rows.borrow();
        let row = rows.get(index)?;
        let song = &row.song;
        let listened = self.minutes.borrow().get(&song.id).copied().unwrap_or(0);
        Some(SongItem {
            id: song.id as i32, title: song.title.as_str().into(), artist: song.artist.as_str().into(), album: song.album.as_str().into(),
            length: if song.duration > 0.0 { text::clock(song.duration).into() } else { Default::default() },
            minutes: if listened > 0 { text::spoken(listened).into() } else { "–".into() },
            picture: self.pictures.get(song.cover.as_deref(), 96), favorite: song.favorite, online: song.stream_target().is_some(),
            current: self.current.get() == Some(if self.by_key { row.key } else { song.id }), selected: self.selected.borrow().contains(&index), badge: Default::default(),
        })
    }
    fn model_tracker(&self) -> &dyn ModelTracker { &self.notify }
    fn as_any(&self) -> &dyn std::any::Any { self }
}

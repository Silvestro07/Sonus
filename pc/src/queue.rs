//! What plays next. No sound and no window here, so the rules can be tested.
use crate::db::Song;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Repeat { #[default] Off, All, One }
impl Repeat {
    pub fn from_number(number: i64) -> Self { match number { 1 => Self::All, 2 => Self::One, _ => Self::Off } }
    pub fn number(self) -> i64 { self as i64 }
    pub fn next(self) -> Self { Self::from_number((self.number() + 1) % 3) }
}

/// A song in the queue. `key` tells two copies of the same song apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Queued { pub key: u64, pub song: Song }

#[derive(Default)]
pub struct Queue { pub items: Vec<Queued>, original: Vec<Queued>, pub index: Option<usize>, pub shuffle: bool, pub repeat: Repeat, keys: u64, random: u64 }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step { Play, ShowPaused, Stop }

impl Queue {
    fn wrap(&mut self, songs: Vec<Song>) -> Vec<Queued> { songs.into_iter().map(|song| { self.keys += 1; Queued { key: self.keys, song } }).collect() }
    fn below(&mut self, limit: usize) -> usize {
        if self.random == 0 { self.random = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |time| time.as_nanos() as u64) | 1; }
        self.random ^= self.random << 13; self.random ^= self.random >> 7; self.random ^= self.random << 17;
        (self.random % limit.max(1) as u64) as usize
    }
    fn mix(&mut self, from: usize) { for index in (from + 1..self.items.len()).rev() { let other = from + self.below(index - from + 1); self.items.swap(index, other); } }

    pub fn current(&self) -> Option<&Song> { self.index.and_then(|index| self.items.get(index)).map(|item| &item.song) }
    pub fn upcoming(&self, count: usize) -> Vec<Song> { self.items.iter().skip(self.index.map_or(0, |index| index + 1)).take(count).map(|item| item.song.clone()).collect() }

    /// Starts a new queue. Without `start` the first song is chosen (at random when shuffling).
    pub fn set(&mut self, songs: Vec<Song>, start: Option<usize>, shuffle: Option<bool>) {
        if songs.is_empty() { return; }
        if let Some(shuffle) = shuffle { self.shuffle = shuffle; }
        self.items = self.wrap(songs);
        self.original = self.items.clone();
        let start = start.filter(|start| *start < self.items.len());
        if self.shuffle {
            let first = start.unwrap_or_else(|| { let count = self.items.len(); self.below(count) });
            self.items.swap(0, first);
            self.mix(1);
            self.index = Some(0);
        } else { self.index = Some(start.unwrap_or(0)); }
    }
    pub fn append(&mut self, songs: Vec<Song>) { let songs = self.wrap(songs); self.items.extend(songs.clone()); self.original.extend(songs); }
    pub fn insert_next(&mut self, songs: Vec<Song>) {
        let songs = self.wrap(songs);
        let at = self.index.map_or(0, |index| index + 1).min(self.items.len());
        self.items.splice(at..at, songs.clone());
        self.original.extend(songs);
    }
    pub fn remove(&mut self, index: usize) {
        if Some(index) == self.index || index >= self.items.len() { return; }
        let removed = self.items.remove(index);
        self.original.retain(|item| item.key != removed.key);
        if let Some(current) = self.index && index < current { self.index = Some(current - 1); }
    }
    pub fn move_item(&mut self, from: usize, to: usize) {
        if from >= self.items.len() { return; }
        let current = self.index.map(|index| self.items[index].key);
        let item = self.items.remove(from);
        self.items.insert(to.min(self.items.len()), item);
        self.index = current.and_then(|key| self.items.iter().position(|item| item.key == key));
    }
    /// The same songs in another order (places of now).
    pub fn arrange(&mut self, order: &[usize]) { if order.len() == self.items.len() { self.items = order.iter().map(|place| self.items[*place].clone()).collect(); self.original = self.items.clone(); } }
    pub fn clear_upcoming(&mut self) { if let Some(index) = self.index { self.items.truncate(index + 1); self.original = self.items.clone(); } }
    pub fn jump(&mut self, index: usize) -> bool { let valid = index < self.items.len(); if valid { self.index = Some(index); } valid }

    /// `automatic` = the song ended by itself.
    pub fn next(&mut self, automatic: bool) -> Step {
        let Some(index) = self.index else { return Step::Stop };
        if index + 1 < self.items.len() { self.index = Some(index + 1); return Step::Play; }
        if self.repeat != Repeat::All && automatic { return Step::Stop; }
        if self.shuffle && self.items.len() > 1 {
            let current = self.items[index].key;
            self.mix(0);
            if self.items[0].key == current { self.items.rotate_left(1); }
        }
        self.index = Some(0);
        if self.repeat == Repeat::All { Step::Play } else { Step::ShowPaused }
    }
    pub fn previous(&mut self) -> bool { match self.index { Some(index) if index > 0 => { self.index = Some(index - 1); true } _ => false } }
    pub fn set_shuffle(&mut self, enabled: bool) {
        if enabled == self.shuffle { return; }
        self.shuffle = enabled;
        let Some(index) = self.index else { return };
        if enabled { self.mix(index + 1); return; }
        let current = self.items[index].key;
        self.items = self.original.clone();
        self.index = Some(self.items.iter().position(|item| item.key == current).unwrap_or(0));
    }
    /// New title, cover, favorite... for every copy of the song.
    pub fn update(&mut self, song: &Song) { for item in self.items.iter_mut().chain(&mut self.original).filter(|item| item.song.id == song.id) { item.song = song.clone(); } }
    /// Returns true when the current song was among the deleted ones.
    pub fn forget(&mut self, ids: &[i64]) -> bool {
        let gone = |item: &Queued| ids.contains(&item.song.id);
        let Some(index) = self.index else { self.items.retain(|item| !gone(item)); return false };
        let current_gone = gone(&self.items[index]);
        let before = self.items[..index].iter().filter(|item| !gone(item)).count();
        self.items.retain(|item| !gone(item));
        self.original.retain(|item| !gone(item));
        self.index = if self.items.is_empty() { None } else { Some(before.min(self.items.len() - 1)) };
        current_gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(count: i64) -> Vec<Song> { (1..=count).map(|id| Song { id, ..Default::default() }).collect() }
    fn ids(queue: &Queue) -> Vec<i64> { queue.items.iter().map(|item| item.song.id).collect() }
    fn now(queue: &Queue) -> i64 { queue.current().map_or(0, |song| song.id) }

    #[test]
    fn plays_in_order_and_repeats() {
        let mut queue = Queue::default();
        queue.set(songs(3), Some(1), None);
        assert_eq!((now(&queue), queue.next(true), now(&queue)), (2, Step::Play, 3));
        assert_eq!((queue.next(true), now(&queue)), (Step::Stop, 3));
        assert_eq!((queue.next(false), now(&queue)), (Step::ShowPaused, 1));
        queue.repeat = Repeat::All;
        queue.jump(2);
        assert_eq!((queue.next(true), now(&queue)), (Step::Play, 1));
        assert!(!queue.previous());
    }
    #[test]
    fn shuffle_keeps_the_current_song_and_can_be_undone() {
        let mut queue = Queue::default();
        queue.set(songs(50), Some(9), Some(true));
        assert_eq!(now(&queue), 10);
        let mut sorted = ids(&queue);
        assert_ne!(sorted[1..], (1..=50).filter(|id| *id != 10).collect::<Vec<_>>()[..]);
        sorted.sort();
        assert_eq!(sorted, (1..=50).collect::<Vec<_>>());
        queue.next(false);
        let song = now(&queue);
        queue.set_shuffle(false);
        assert_eq!((ids(&queue), now(&queue)), ((1..=50).collect(), song));
    }
    #[test]
    fn edits_never_change_what_is_playing() {
        let mut queue = Queue::default();
        queue.set(songs(5), Some(2), None);
        queue.insert_next(songs(1));
        assert_eq!(ids(&queue), [1, 2, 3, 1, 4, 5]);
        queue.move_item(5, 0);
        queue.remove(1);
        queue.remove(2); // the current one stays
        assert_eq!((ids(&queue), now(&queue)), (vec![5, 2, 3, 1, 4], 3));
        assert!(!queue.forget(&[2, 1]));
        assert_eq!((ids(&queue), now(&queue)), (vec![5, 3, 4], 3));
        assert!(queue.forget(&[3]));
        assert_eq!(now(&queue), 4);
        queue.forget(&[4, 5]);
        assert_eq!((queue.index, queue.next(true)), (None, Step::Stop));
    }
}

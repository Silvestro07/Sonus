//! The mix editor without its window: which part of each song plays, where, and with which fades.
use crate::{db::Song, files::Clip};
use std::path::PathBuf;

pub const SHORTEST: i64 = 100;
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Join { Crossfade, Overlap, Cut, Gap }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grab { Move, Start, End, FadeIn, FadeOut }
/// `id` stays the same while the piece is edited; `color` is its place in the list of colours.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece { pub id: u64, pub song: Song, pub path: PathBuf, pub length: i64, pub color: usize, pub start: i64, pub end: i64, pub at: i64, pub fade_in: i64, pub fade_out: i64, pub volume: i64 }
impl Piece {
    pub fn len(&self) -> i64 { self.end - self.start }
    pub fn finish(&self) -> i64 { self.at + self.len() }
    fn tidy(&mut self) {
        self.end = self.end.clamp(SHORTEST.min(self.length), self.length);
        self.start = self.start.clamp(0, (self.end - SHORTEST).max(0));
        self.at = self.at.max(0);
        self.fade_in = self.fade_in.clamp(0, self.len());
        self.fade_out = self.fade_out.clamp(0, self.len());
        self.volume = self.volume.clamp(0, 200);
    }
}

#[derive(Default)]
pub struct Mix { pub pieces: Vec<Piece>, pub selected: Option<u64>, pub cursor: i64, undo: Vec<Vec<Piece>>, redo: Vec<Vec<Piece>>, next: u64, grabbed: Option<(u64, Grab, Vec<Piece>)> }
impl Mix {
    pub fn total(&self) -> i64 { self.pieces.iter().map(Piece::finish).max().unwrap_or(0) }
    pub fn chosen(&self) -> Option<&Piece> { self.pieces.iter().find(|piece| Some(piece.id) == self.selected) }
    /// In the order in which they are heard.
    pub fn ordered(&self) -> Vec<u64> { let mut list: Vec<&Piece> = self.pieces.iter().collect(); list.sort_by_key(|piece| piece.at); list.into_iter().map(|piece| piece.id).collect() }
    fn get(&mut self, id: u64) -> Option<&mut Piece> { self.pieces.iter_mut().find(|piece| piece.id == id) }
    fn before(&self, id: u64) -> Option<u64> { let order = self.ordered(); let place = order.iter().position(|other| *other == id)?; place.checked_sub(1).map(|place| order[place]) }
    /// Lane of every piece, in the order of `pieces`: what plays at the same time goes on different lanes.
    pub fn lanes(&self) -> (Vec<usize>, usize) {
        let mut ends: Vec<i64> = Vec::new();
        let mut lanes = vec![0; self.pieces.len()];
        let mut order: Vec<usize> = (0..self.pieces.len()).collect();
        order.sort_by_key(|index| self.pieces[*index].at);
        for index in order {
            let piece = &self.pieces[index];
            let lane = ends.iter().position(|end| piece.at >= *end).unwrap_or_else(|| { ends.push(0); ends.len() - 1 });
            ends[lane] = piece.finish();
            lanes[index] = lane;
        }
        (lanes, ends.len().max(2))
    }
    fn remember(&mut self) { self.undo.push(self.pieces.clone()); if self.undo.len() > 60 { self.undo.remove(0); } self.redo.clear(); }
    pub fn can_undo(&self) -> bool { !self.undo.is_empty() }
    pub fn can_redo(&self) -> bool { !self.redo.is_empty() }
    pub fn undo(&mut self) { if let Some(old) = self.undo.pop() { self.redo.push(std::mem::replace(&mut self.pieces, old)); self.keep_selection(); } }
    pub fn redo(&mut self) { if let Some(new) = self.redo.pop() { self.undo.push(std::mem::replace(&mut self.pieces, new)); self.keep_selection(); } }
    fn keep_selection(&mut self) { if self.chosen().is_none() { self.selected = None; } }

    /// Puts a piece after the one before it; everything later moves along.
    fn join(&mut self, id: u64, join: Join, lasts: i64) -> bool {
        let Some(before) = self.before(id) else { return false };
        let order = self.ordered();
        let later: Vec<u64> = order[order.iter().position(|other| *other == id).unwrap_or(0) + 1..].to_vec();
        let (Some(first), Some(second)) = (self.pieces.iter().find(|piece| piece.id == before).cloned(), self.pieces.iter().find(|piece| piece.id == id).cloned()) else { return false };
        let overlap = lasts.clamp(0, (first.len().min(second.len()) as f64 * 0.9) as i64);
        let (at, fades) = match join { Join::Crossfade => (first.finish() - overlap, Some(overlap)), Join::Overlap => (first.finish() - overlap, Some(0)), Join::Cut => (first.finish(), Some(0)), Join::Gap => (first.finish() + lasts, None) };
        let shift = at - second.at;
        if let Some(fade) = fades { if let Some(piece) = self.get(before) { piece.fade_out = fade; piece.tidy(); } if let Some(piece) = self.get(id) { piece.fade_in = fade; } }
        if let Some(piece) = self.get(id) { piece.at = at; piece.tidy(); }
        for other in later { if let Some(piece) = self.get(other) { piece.at = (piece.at + shift).max(0); } }
        true
    }
    pub fn add(&mut self, songs: Vec<(Song, PathBuf)>, join: Join, lasts: i64) {
        if songs.is_empty() { return; }
        if !self.pieces.is_empty() { self.remember(); }
        for (song, path) in songs {
            self.next += 1;
            let length = ((song.duration * 1000.0) as i64).max(1000);
            let (id, at) = (self.next, self.total());
            self.pieces.push(Piece { id, song, path, length, color: self.next as usize - 1, start: 0, end: length, at, fade_in: 0, fade_out: 0, volume: 100 });
            self.join(id, join, lasts);
        }
        if self.selected.is_none() { self.selected = self.pieces.first().map(|piece| piece.id); }
    }
    /// The real length, once the sound has been read.
    pub fn measured(&mut self, id: u64, length: i64) {
        let Some(piece) = self.get(id).filter(|piece| length > 0 && (length - piece.length).abs() > 50) else { return };
        let (at, end) = (piece.at, piece.finish());
        if piece.end >= piece.length - 50 { piece.end = length; }
        piece.length = length;
        piece.tidy();
        // What comes later keeps its distance from the end of this one
        let shift = piece.finish() - end;
        for other in self.pieces.iter_mut().filter(|other| other.id != id && other.at > at) { other.at = (other.at + shift).max(0); }
    }
    pub fn join_selected(&mut self, join: Join, lasts: i64) -> bool { let Some(id) = self.selected.filter(|id| self.before(*id).is_some()) else { return false }; self.remember(); self.join(id, join, lasts) }
    pub fn join_all(&mut self, join: Join, lasts: i64) { if self.pieces.len() > 1 { self.remember(); for id in self.ordered().into_iter().skip(1) { self.join(id, join, lasts); } } }
    pub fn remove(&mut self, join: Join, lasts: i64) {
        let Some(id) = self.selected.filter(|_| self.chosen().is_some()) else { return };
        self.remember();
        let order = self.ordered();
        let next = order.iter().position(|other| *other == id).and_then(|place| order.get(place + 1).copied());
        self.pieces.retain(|piece| piece.id != id);
        if let Some(next) = next { self.join(next, join, lasts); }
        self.selected = next.or_else(|| self.ordered().last().copied());
    }
    pub fn split(&mut self) -> bool {
        let cursor = self.cursor;
        let Some(old) = self.chosen().filter(|piece| cursor > piece.at + SHORTEST && cursor < piece.finish() - SHORTEST).cloned() else { return false };
        self.remember();
        self.next += 1;
        let middle = old.start + cursor - old.at;
        let mut second = Piece { id: self.next, start: middle, at: cursor, fade_in: 0, ..old.clone() };
        second.tidy();
        if let Some(first) = self.get(old.id) { first.end = middle; first.fade_out = 0; first.tidy(); }
        self.pieces.push(second);
        self.selected = Some(self.next);
        true
    }
    pub fn change(&mut self, change: impl FnOnce(&mut Piece)) { if let Some(id) = self.selected { self.remember(); if let Some(piece) = self.get(id) { change(piece); piece.tidy(); } } }

    // ---------- dragging ----------
    pub fn grab(&mut self, id: u64, grab: Grab) { self.selected = Some(id); self.grabbed = Some((id, grab, self.pieces.clone())); }
    /// `by` is counted from where the drag began. `snap`: how near an edge has to be to stick to it, 0 = never. Returns where it stuck.
    pub fn drag(&mut self, by: i64, snap: i64, with_later: bool) -> Option<i64> {
        let (id, grab, old) = self.grabbed.clone()?;
        let was = old.iter().find(|piece| piece.id == id)?.clone();
        self.pieces = old.clone();
        let mut edges: Vec<i64> = vec![0, self.cursor];
        for piece in old.iter().filter(|piece| piece.id != id && !(with_later && piece.at > was.at)) { edges.extend([piece.at, piece.finish()]); }
        let nearest = |at: i64| edges.iter().copied().filter(|edge| (edge - at).abs() <= snap && snap > 0).min_by_key(|edge| (edge - at).abs());
        let mut stuck = None;
        let mut settle = |at: i64| { if let Some(edge) = nearest(at) { stuck = Some(edge); edge } else { at } };
        let mut piece = was.clone();
        match grab {
            Grab::Move => {
                let at = (was.at + by).max(0);
                let start = nearest(at).map(|edge| edge - at);
                let end = nearest(at + was.len()).map(|edge| edge - at - was.len());
                let shift = match (start, end) { (Some(a), Some(b)) => if a.abs() <= b.abs() { a } else { b }, (a, b) => a.or(b).unwrap_or(0) };
                if start.or(end).is_some() { stuck = Some(if Some(shift) == start { at + shift } else { at + was.len() + shift }); }
                piece.at = (at + shift).max(0);
            }
            Grab::Start => { let edge = settle(was.at + by).clamp((was.at - was.start).max(0), was.finish() - SHORTEST); piece.start = was.start + edge - was.at; piece.at = edge; }
            Grab::End => { let edge = settle(was.finish() + by); piece.end = (was.start + edge - was.at).clamp(was.start + SHORTEST, was.length); }
            Grab::FadeIn => piece.fade_in = was.fade_in + by,
            Grab::FadeOut => piece.fade_out = was.fade_out - by,
        }
        piece.tidy();
        let shift = piece.at - was.at;
        if grab == Grab::Move && with_later { for other in self.pieces.iter_mut().filter(|other| other.id != id && other.at > was.at) { other.at = (other.at + shift).max(0); } }
        if let Some(place) = self.pieces.iter_mut().find(|other| other.id == id) { *place = piece; }
        stuck
    }
    pub fn drop(&mut self) { if let Some((_, _, old)) = self.grabbed.take() && old != self.pieces { self.undo.push(old); if self.undo.len() > 60 { self.undo.remove(0); } self.redo.clear(); } }

    pub fn clips(&self) -> Vec<Clip> { self.pieces.iter().map(|piece| Clip { path: piece.path.clone(), start_ms: piece.start, end_ms: piece.end, position_ms: piece.at, fade_in_ms: piece.fade_in, fade_out_ms: piece.fade_out, volume: piece.volume as f64 / 100.0 }).collect() }
    pub fn songs(&self) -> Vec<Song> { let mut list: Vec<Song> = Vec::new(); for id in self.ordered() { if let Some(piece) = self.pieces.iter().find(|piece| piece.id == id) && list.iter().all(|song| song.path != piece.song.path) { list.push(piece.song.clone()); } } list }
    pub fn name(&self) -> String {
        let titles: Vec<String> = self.songs().into_iter().map(|song| song.title).collect();
        match titles.len() { 0 => "Mix".into(), 1..=3 => titles.join(" + "), count => format!("{} +{}", titles[..3].join(" + "), count - 3) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mix() -> Mix {
        let song = |name: &str, length: f64| (Song { title: name.into(), path: name.into(), duration: length, ..Default::default() }, PathBuf::from(name));
        let mut mix = Mix::default();
        mix.add(vec![song("A", 10.0), song("B", 20.0), song("C", 5.0)], Join::Crossfade, 3000);
        mix
    }
    fn places(mix: &Mix) -> Vec<i64> { mix.pieces.iter().map(|piece| piece.at).collect() }
    #[test]
    fn songs_are_joined_moved_and_split() {
        let mut mix = mix();
        assert_eq!((places(&mix), mix.total(), mix.name()), (vec![0, 7000, 24000], 29000, "A + B + C".into()));
        assert_eq!((mix.pieces[0].fade_out, mix.pieces[1].fade_in, mix.lanes()), (3000, 3000, (vec![0, 1, 0], 2)));
        mix.selected = Some(2);
        assert!(mix.join_selected(Join::Gap, 1000));
        assert_eq!(places(&mix), [0, 11000, 28000]);
        mix.join_all(Join::Cut, 0);
        assert_eq!(places(&mix), [0, 10000, 30000]);
        mix.cursor = 15000;
        assert!(mix.split());
        assert_eq!((mix.pieces.len(), mix.pieces[1].end, mix.pieces[3].start, mix.pieces[3].at), (4, 5000, 5000, 15000));
        assert!(!mix.split());
        mix.undo(); mix.undo(); mix.undo();
        assert_eq!(places(&mix), [0, 7000, 24000]);
        assert!(!mix.can_undo() && mix.can_redo());
        mix.redo();
        assert_eq!(places(&mix), [0, 11000, 28000]);
        mix.selected = Some(1);
        mix.remove(Join::Cut, 0);
        assert_eq!((mix.pieces.len(), mix.selected), (2, Some(2)));
    }
    #[test]
    fn real_lengths_keep_the_joins() {
        let mut mix = mix();
        mix.measured(1, 12000);
        assert_eq!((places(&mix), mix.pieces[0].end), (vec![0, 9000, 26000], 12000));
    }
    #[test]
    fn dragging_snaps_trims_and_can_be_undone() {
        let mut mix = mix();
        mix.join_all(Join::Cut, 0);
        mix.grab(2, Grab::Move);
        assert_eq!(mix.drag(150, 200, false), Some(10000));
        assert_eq!((places(&mix), mix.drag(1500, 200, true)), (vec![0, 10000, 30000], None));
        assert_eq!(places(&mix), [0, 11500, 31500]);
        mix.drop();
        mix.grab(2, Grab::Start);
        mix.drag(2000, 0, false);
        assert_eq!((mix.pieces[1].start, mix.pieces[1].at, mix.pieces[1].finish()), (2000, 13500, 31500));
        mix.drag(-99999, 0, false);
        assert_eq!((mix.pieces[1].start, mix.pieces[1].at), (0, 11500));
        mix.grab(2, Grab::End);
        mix.drag(-99999, 0, false);
        assert_eq!(mix.pieces[1].len(), SHORTEST);
        mix.drag(99999, 0, false);
        assert_eq!(mix.pieces[1].end, 20000);
        mix.grab(2, Grab::FadeOut);
        mix.drag(-4000, 0, false);
        assert_eq!(mix.pieces[1].fade_out, 4000);
        mix.drop();
        mix.undo();
        assert_eq!(mix.pieces[1].fade_out, 0);
    }
}

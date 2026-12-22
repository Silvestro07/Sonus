//! What a room agrees on: the shared state, clocks, who decides, votes and the voice measure. The messages are those of 1.x;
//! newer things travel in extra fields and topics that older versions ignore.
use crate::{db::Song, web::video_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

pub fn now_ms() -> i64 { (crate::db::now() * 1000.0) as i64 }
fn normal(text: &str) -> String {
    let ascii: String = text.nfkd().filter(char::is_ascii).collect::<String>().to_lowercase();
    ascii.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}
pub fn track_key(title: &str, artist: &str, url: Option<&str>) -> String { match url.and_then(video_id) { Some(id) => format!("yt:{id}"), None => format!("t:{}|{}", normal(title), normal(artist)) } }

fn text<'a, D: serde::Deserializer<'a>>(input: D) -> Result<String, D::Error> { Ok(Option::<String>::deserialize(input)?.unwrap_or_default()) }
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Track {
    #[serde(deserialize_with = "text")] pub key: String, #[serde(deserialize_with = "text")] pub title: String, #[serde(deserialize_with = "text")] pub artist: String, #[serde(deserialize_with = "text")] pub album: String,
    pub duration: f64, pub url: Option<String>, pub query: Option<String>,
    #[serde(rename = "fileId", skip_serializing_if = "Option::is_none")] pub file: Option<String>, #[serde(rename = "fileExt", skip_serializing_if = "Option::is_none")] pub extension: Option<String>,
}
impl Track {
    /// What others need to find the same song: its YouTube link, or title and artist to look for.
    pub fn of(song: &Song) -> Self {
        let url = song.url.as_deref().filter(|url| song.source != "cut" && !url.is_empty());
        Self { key: track_key(&song.title, &song.artist, url), title: song.title.clone(), artist: song.artist.clone(), album: song.album.clone(), duration: song.duration, url: url.filter(|url| video_id(url).is_some()).map(str::to_owned), query: song.stream_target().filter(|target| target.starts_with("ytsearch")).map(str::to_owned), file: None, extension: None }
    }
    /// Where a song that is not in the library is taken from.
    pub fn target(&self) -> String { self.url.clone().or_else(|| self.query.clone()).unwrap_or_else(|| if self.artist.is_empty() { format!("ytsearch1:{} audio", self.title) } else { format!("ytsearch1:{} - {} audio", self.artist, self.title) }) }
}
/// Speed and reverb are the same for everybody; the bass depends on your own speakers.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Sound { pub rate: f64, #[serde(rename = "keepPitch")] pub keep_pitch: bool, #[serde(rename = "reverbWet")] pub wet: f64, #[serde(rename = "reverbSize")] pub size: f64 }
impl PartialEq for Sound { fn eq(&self, other: &Self) -> bool { (self.rate - other.rate).abs() < 0.001 && self.keep_pitch == other.keep_pitch && (self.wet - other.wet).abs() < 0.001 && (self.size - other.size).abs() < 0.001 } }

fn lenient<'a, D: serde::Deserializer<'a>>(input: D) -> Result<Option<Sound>, D::Error> { Ok(serde_json::from_value(Value::deserialize(input)?).ok()) }
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State { pub queue: Vec<Track>, pub index: i64, #[serde(rename = "positionMs")] pub position: f64, pub playing: bool, pub at: f64, #[serde(deserialize_with = "lenient")] pub effects: Option<Sound>, pub version: i64, #[serde(deserialize_with = "text")] pub by: String }
impl State {
    pub fn track(&self) -> Option<&Track> { usize::try_from(self.index).ok().and_then(|index| self.queue.get(index)) }
    pub fn key(&self) -> Option<&str> { self.track().map(|track| track.key.as_str()) }
    /// Every change has the next number; with the same number the smaller name wins, so everybody ends up with the same state.
    pub fn newer_than(&self, other: &Self) -> bool { if self.version != other.version { self.version > other.version } else { self.by < other.by } }
    /// Milliseconds into the song now. `offset`: clock of who sent it minus mine.
    pub fn expected(&self, now: i64, offset: f64) -> f64 {
        let mut position = self.position;
        if self.playing { position += (now as f64 - (self.at - offset)).max(0.0) * self.effects.map_or(1.0, |effects| effects.rate); }
        if let Some(track) = self.track().filter(|track| track.duration > 0.0) { position = position.min(track.duration * 1000.0); }
        position.max(0.0)
    }
}

/// How far the others' clocks are from mine: the measure with the shortest round trip wins.
#[derive(Default)]
pub struct Clocks(HashMap<String, Vec<(i64, f64)>>);
impl Clocks {
    pub fn pong(&mut self, peer: &str, sent: i64, theirs: i64, received: i64) {
        let trip = received - sent;
        if !(0..=20000).contains(&trip) { return; }
        let samples = self.0.entry(peer.to_owned()).or_default();
        samples.push((trip, theirs as f64 - (sent + received) as f64 / 2.0));
        if samples.len() > 5 { samples.remove(0); }
    }
    pub fn offset(&self, peer: &str) -> f64 { self.0.get(peer).and_then(|samples| samples.iter().min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))).map_or(0.0, |sample| sample.1) }
    pub fn trip(&self, peer: &str) -> Option<i64> { self.0.get(peer)?.iter().map(|sample| sample.0).min() }
    pub fn forget(&mut self, peer: &str) { self.0.remove(peer); }
}

/// Someone in the room. `up` and `skip` are votes; 1.x sends neither, nor `app`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Peer { #[serde(deserialize_with = "text")] pub id: String, #[serde(deserialize_with = "text")] pub name: String, #[serde(deserialize_with = "text")] pub photo: String, #[serde(rename = "joinedAt")] pub joined: i64, pub app: i64, pub up: Vec<String>, pub skip: Option<String> }

/// How the room is run, kept on the server under `info`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules { pub name: String, pub host: String, #[serde(rename = "hostOnly")] pub host_only: bool, #[serde(rename = "votedFirst")] pub voted_first: bool, pub removed: Vec<String>, pub version: i64 }

/// The host, or who has been there longest (with an app that knows about hosts) while the host is away.
pub fn host<'a>(rules: &'a Rules, peers: &'a HashMap<String, Peer>) -> Option<&'a str> {
    if peers.contains_key(&rules.host) { return Some(&rules.host); }
    peers.values().filter(|peer| peer.app >= 2).min_by_key(|peer| (peer.joined, &peer.id)).map(|peer| peer.id.as_str())
}
pub fn votes(peers: &HashMap<String, Peer>, key: &str) -> usize { peers.values().filter(|peer| peer.up.iter().any(|vote| vote == key)).count() }
/// (votes to skip this song, votes needed): more than half of the people.
pub fn skip_votes(peers: &HashMap<String, Peer>, key: &str) -> (usize, usize) { (peers.values().filter(|peer| peer.skip.as_deref() == Some(key)).count(), peers.len() / 2 + 1) }
/// The coming songs with the most voted first; equal ones keep their order. None when nothing moves.
pub fn voted_order(keys: &[String], current: usize, peers: &HashMap<String, Peer>) -> Option<Vec<usize>> {
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.get_mut(current + 1..)?.sort_by_key(|index| std::cmp::Reverse(votes(peers, &keys[*index])));
    order.iter().enumerate().any(|(place, index)| place != *index).then_some(order)
}

/// "Sincronizza voci": how late two people hear each other on a call, measured by tapping along.
pub mod voices {
    use super::*;
    const BEAT: i64 = 1000;
    const BEATS: i64 = 8;
    pub const COUNTDOWN: i64 = 4000;
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Phase { pub kind: String, pub singer: Option<String>, pub beats: Vec<f64> }
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Plan { pub initiator: String, pub partner: String, #[serde(rename = "beatMs")] pub beat: f64, pub phases: Vec<Phase> }
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Role { Click, Sing, Listen }
    impl Plan {
        pub fn new(me: &str, partner: &str, start: i64) -> Self {
            let phase = |turn: i64, kind: &str, singer: Option<&str>| Phase { kind: kind.into(), singer: singer.map(str::to_owned), beats: (0..BEATS).map(|beat| (start + turn * (BEATS * BEAT + 2500) + beat * BEAT) as f64).collect() };
            Self { initiator: me.into(), partner: partner.into(), beat: BEAT as f64, phases: vec![phase(0, "calibrate", None), phase(1, "singer", Some(me)), phase(2, "singer", Some(partner))] }
        }
        pub fn in_my_clock(mut self, offset: f64) -> Self { for beat in self.phases.iter_mut().flat_map(|phase| &mut phase.beats) { *beat -= offset; } self }
        pub fn valid(&self) -> bool { self.phases.len() == 3 && self.beat >= 200.0 && self.phases.iter().all(|phase| (4..=60).contains(&phase.beats.len())) }
        pub fn role(&self, phase: usize, me: &str) -> Role { let phase = &self.phases[phase]; if phase.kind == "calibrate" { Role::Click } else if phase.singer.as_deref() == Some(me) { Role::Sing } else { Role::Listen } }
        pub fn end(&self) -> f64 { self.phases.last().and_then(|phase| phase.beats.last()).copied().unwrap_or(0.0) + self.beat + 600.0 }
    }
    fn median(mut values: Vec<f64>) -> f64 { values.sort_by(f64::total_cmp); let middle = values.len() / 2; if values.len() % 2 == 1 { values[middle] } else { (values[middle - 1] + values[middle]) / 2.0 } }
    /// How late the taps are, or why they cannot be used.
    pub fn measure(taps: &[f64], beats: &[f64], beat: f64) -> Result<f64, &'static str> {
        let mut late: std::collections::BTreeMap<i64, f64> = Default::default();
        for tap in taps {
            let index = ((tap - beats.first().copied().unwrap_or(0.0) + 150.0) / beat).floor() as i64;
            // The first two are for getting into the rhythm
            if (2..beats.len() as i64).contains(&index) { late.entry(index).or_insert(tap - beats[index as usize]); }
        }
        let late: Vec<f64> = late.into_values().collect();
        if late.len() < 3 { return Err("Pochi tocchi: tocca a ogni colpo che senti"); }
        let middle = median(late.clone());
        if median(late.iter().map(|value| (value - middle).abs()).collect()) * 1.4826 > 180.0 { return Err("Tocchi troppo irregolari: prova a tenere il ritmo"); }
        Ok(middle)
    }
    /// (my delay, theirs). `me`: I hear the other in time; `them`: the other hears me; `half`: in between.
    pub fn delays(mode: &str, mine: f64, theirs: f64) -> (i64, i64) {
        let relative = match mode { "me" => mine, "them" => -theirs, _ => (mine - theirs) / 2.0 }.clamp(-3000.0, 3000.0).round_ties_even() as i64;
        (relative.max(0), (-relative).max(0))
    }
    /// How late each one still hears the other: (me, them).
    pub fn mismatch(mode: &str, mine: f64, theirs: f64) -> (i64, i64) { let (a, b) = delays(mode, mine, theirs); let relative = (a - b) as f64; ((mine - relative).round() as i64, (theirs + relative).round() as i64) }
}

/// Playlists shared with a code: everybody's changes are joined, in the same way on every copy.
pub mod shared {
    use super::*;
    use serde_json::{Map, json};
    /// The text Python's json.dumps(sort_keys=True) gives: ties are decided by comparing it, so it has to be the same.
    fn python(value: &Value) -> String {
        match value {
            Value::Array(list) => format!("[{}]", list.iter().map(python).collect::<Vec<_>>().join(", ")),
            Value::Object(map) => { let mut keys: Vec<&String> = map.keys().collect(); keys.sort(); format!("{{{}}}", keys.into_iter().map(|key| format!("{}: {}", python(&Value::String(key.clone())), python(&map[key]))).collect::<Vec<_>>().join(", ")) }
            Value::String(text) => { let mut out = String::new(); for unit in Value::String(text.clone()).to_string().encode_utf16() { if unit < 128 { out.push(unit as u8 as char); } else { out.push_str(&format!("\\u{unit:04x}")); } } out }
            other => other.to_string(),
        }
    }
    fn number(value: &Value, key: &str) -> f64 { value[key].as_f64().unwrap_or(0.0) }
    fn map<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> { value[key].as_object().into_iter().flatten() }
    fn order(value: &Value) -> impl Iterator<Item = &str> { value["order"].as_array().into_iter().flatten().filter_map(Value::as_str) }
    /// The same song twice becomes key, key#2, key#3.
    pub fn assign_keys(base: &[String], stored: &[Option<String>]) -> Vec<String> {
        let mut used: std::collections::HashSet<String> = stored.iter().flatten().cloned().collect();
        base.iter().zip(stored).map(|(base, stored)| stored.clone().unwrap_or_else(|| {
            let key = std::iter::once(base.clone()).chain((2..).map(|number| format!("{base}#{number}"))).find(|key| !used.contains(key)).expect("endless");
            used.insert(key.clone());
            key
        })).collect()
    }
    pub struct Look { pub name: String, pub description: String, pub cover: String }
    /// `previous`: the last version everybody had.
    pub fn build(look: &Look, entries: &[(String, Track)], previous: Option<&Value>, now: i64) -> Value {
        let empty = json!({});
        let old = previous.unwrap_or(&empty);
        let mut removed: Map<String, Value> = map(old, "removed").map(|(key, when)| (key.clone(), when.clone())).collect();
        let mut tracks = Map::new();
        for (key, track) in entries {
            tracks.insert(key.clone(), old["tracks"].get(key).cloned().unwrap_or_else(|| json!({ "title": track.title, "artist": track.artist, "album": track.album, "duration": track.duration, "url": track.url, "query": track.query, "addedAt": now })));
            removed.shift_remove(key);
        }
        for (key, _) in map(old, "tracks") { if !tracks.contains_key(key) { removed.insert(key.clone(), now.into()); } }
        removed.retain(|_, when| when.as_f64().unwrap_or(0.0) >= (now - 90 * 86_400_000) as f64);
        let same_order = previous.is_some() && order(old).filter(|key| tracks.contains_key(*key)).eq(entries.iter().map(|entry| entry.0.as_str()));
        let same_look = previous.is_some() && old["name"] == look.name && old["description"] == look.description && old["cover"] == look.cover;
        let kept = |same: bool, key: &str| if same { old.get(key).cloned().unwrap_or(now.into()) } else { now.into() };
        json!({ "name": look.name, "description": look.description, "cover": look.cover, "metaAt": kept(same_look, "metaAt"), "removed": removed, "order": entries.iter().map(|entry| &entry.0).collect::<Vec<_>>(), "orderAt": kept(same_order, "orderAt"), "tracks": tracks })
    }
    /// Additions of both stay, a removal wins over an older addition, order and name come from the latest edit.
    pub fn merge(first: &Value, second: &Value) -> Value {
        let mut tracks: Map<String, Value> = Map::new();
        let mut removed: Map<String, Value> = Map::new();
        let rank = |track: &Value| (number(track, "addedAt"), python(track));
        for side in [first, second] {
            for (key, track) in map(side, "tracks") { if tracks.get(key).is_none_or(|known| rank(track) > rank(known)) { tracks.insert(key.clone(), track.clone()); } }
            for (key, when) in map(side, "removed") { if removed.get(key).is_none_or(|known| when.as_f64() > known.as_f64()) { removed.insert(key.clone(), when.clone()); } }
        }
        tracks.retain(|key, track| removed.get(key).and_then(Value::as_f64).unwrap_or(-1.0) < number(track, "addedAt"));
        removed.retain(|key, _| !tracks.contains_key(key));
        let later = |time: &str, tie: &str| { let (a, b) = (number(first, time), number(second, time)); if a > b || (a == b && python(&first[tie]) >= python(&second[tie])) { (first, second) } else { (second, first) } };
        let (winner, loser) = later("orderAt", "order");
        let mut list: Vec<String> = Vec::new();
        for key in order(winner).chain(order(loser)) { if tracks.contains_key(key) && !list.iter().any(|known| known == key) { list.push(key.to_owned()); } }
        let mut rest: Vec<&String> = tracks.keys().filter(|key| !list.contains(key)).collect();
        rest.sort_by(|a, b| number(&tracks[*a], "addedAt").total_cmp(&number(&tracks[*b], "addedAt")).then(a.cmp(b)));
        let rest: Vec<String> = rest.into_iter().cloned().collect();
        list.extend(rest);
        let look = later("metaAt", "name").0;
        let word = |key: &str| look[key].as_str().unwrap_or_default();
        let latest = if number(first, "orderAt") >= number(second, "orderAt") { first } else { second };
        json!({ "name": word("name"), "description": word("description"), "cover": word("cover"), "metaAt": look.get("metaAt").cloned().unwrap_or(0.into()), "tracks": tracks, "removed": removed, "order": list, "orderAt": latest.get("orderAt").cloned().unwrap_or(0.into()) })
    }
    /// Without the notes this PC keeps for itself.
    pub fn public(value: &Value) -> Value { Value::Object(map_all(value).filter(|(key, _)| !key.starts_with('_')).map(|(key, value)| (key.clone(), value.clone())).collect()) }
    fn map_all(value: &Value) -> impl Iterator<Item = (&String, &Value)> { value.as_object().into_iter().flatten() }
    pub fn same(first: &Value, second: &Value) -> bool { python(&public(first)) == python(&public(second)) }
}

#[cfg(test)]
mod tests {
    use super::{*, shared::{Look, build, merge, same}};
    #[test]
    fn agrees_with_1x() {
        let old = crate::link::tests::old();
        for case in old["keys"].as_array().unwrap() { assert_eq!(track_key(case[0].as_str().unwrap(), case[1].as_str().unwrap(), case[2].as_str()), case[3].as_str().unwrap()); }
        for (index, case) in old["merges"].as_array().unwrap().iter().enumerate() {
            let entries: Vec<(String, Track)> = case["names"].as_array().unwrap().iter().map(|name| { let name = name.as_str().unwrap(); (track_key(name, "a", None), Track { title: name.into(), artist: "a".into(), duration: 100.0, ..Default::default() }) }).collect();
            let first = build(&Look { name: case["name"].as_str().unwrap().into(), description: String::new(), cover: String::new() }, &entries, Some(&old["base"]), case["at"].as_i64().unwrap());
            assert!(same(&first, &case["first"]), "{index}:\n{first}\n{}", case["first"]);
            for merged in [merge(&case["first"], &case["second"]), merge(&case["second"], &case["first"])] { assert!(same(&merged, &case["merged"]), "{index}:\n{merged}\n{}", case["merged"]); }
        }
        let list = |value: &Value| value.as_array().unwrap().iter().map(|item| item.as_f64().unwrap()).collect::<Vec<_>>();
        let voice = &old["voice"];
        assert_eq!(voices::measure(&list(&voice["taps"]), &list(&voice["beats"]), 1000.0).ok(), voice["measure"].as_f64());
        for case in voice["delays"].as_array().unwrap() { assert_eq!(voices::delays(case[0].as_str().unwrap(), case[1].as_f64().unwrap(), case[2].as_f64().unwrap()), (case[3].as_i64().unwrap(), case[4].as_i64().unwrap())); }
    }
    #[test]
    fn position_follows_the_room() {
        let state: State = serde_json::from_value(serde_json::json!({ "queue": [{ "key": "a", "duration": 100, "url": null }], "index": 0, "positionMs": 5000, "playing": true, "at": 10_000, "effects": { "rate": 1.5, "keepPitch": true, "reverbWet": 0, "reverbSize": 1.8 }, "version": 3, "by": "x" })).unwrap();
        assert_eq!((state.expected(12_000, 0.0), state.expected(12_000, 1000.0), state.expected(900_000, 0.0)), (8000.0, 9500.0, 100_000.0));
        let mut clocks = Clocks::default();
        clocks.pong("x", 0, 600, 1000);
        clocks.pong("x", 2000, 2150, 2100);
        assert_eq!((clocks.offset("x"), clocks.trip("x")), (100.0, Some(100)));
    }
    #[test]
    fn hosts_and_votes() {
        let peer = |id: &str, joined, app, up: &[&str], skip: Option<&str>| (id.to_owned(), Peer { id: id.into(), joined, app, up: up.iter().map(|key| (*key).to_owned()).collect(), skip: skip.map(str::to_owned), ..Default::default() });
        let mut peers: HashMap<String, Peer> = [peer("old", 1, 0, &[], None), peer("b", 5, 2, &["z"], Some("x")), peer("c", 9, 2, &["z", "y"], Some("x"))].into();
        let rules = Rules { host: "c".into(), ..Default::default() };
        assert_eq!((host(&rules, &peers), skip_votes(&peers, "x")), (Some("c"), (2, 2)));
        assert_eq!(voted_order(&["x", "w", "y", "z"].map(str::to_owned), 0, &peers), Some(vec![0, 3, 2, 1]));
        peers.remove("c");
        assert_eq!((host(&rules, &peers), voted_order(&["x", "z", "y"].map(str::to_owned), 0, &peers)), (Some("b"), None));
    }
}

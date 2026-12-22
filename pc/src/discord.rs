//! "Listening to Sonus" on Discord, through the pipe of the Discord app on this PC: no login, no token.
use crate::{db::Song, web::video_id};
use serde_json::{Value, json};
use std::{fs::File, io::{Read, Write}, sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel}, time::{Duration, Instant}};

pub const APP_ID: &str = "";
/// `now` in seconds since 1970; `position` and `duration` in seconds of the song.
pub fn activity(song: &Song, position: f64, duration: f64, playing: bool, rate: f64, now: f64) -> Value {
    // Discord wants between 2 and 128 letters
    let fit = |text: &str| { let text: String = text.chars().take(128).collect(); if text.chars().count() < 2 { format!("{text:<2}") } else { text } };
    let title = fit(if song.title.is_empty() { "Senza titolo" } else { &song.title });
    let artist = if song.artist.is_empty() { "Artista sconosciuto" } else { &song.artist };
    let mut shown = json!({ "type": 2, "details": title, "state": fit(&if playing { artist.to_owned() } else { format!("In pausa · {artist}") }), "assets": { "large_text": fit(if song.album.is_empty() { &title } else { &song.album }), "large_image": "logo" } });
    if let Some(id) = song.url.as_deref().and_then(video_id) {
        shown["assets"]["large_image"] = format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg").into();
        shown["buttons"] = json!([{ "label": "Ascolta su YouTube", "url": format!("https://www.youtube.com/watch?v={id}") }]);
    }
    if playing && duration > 0.0 {
        let rate = if rate > 0.0 { rate } else { 1.0 };
        let start = now - position / rate;
        shown["timestamps"] = json!({ "start": (start * 1000.0) as i64, "end": ((start + duration / rate) * 1000.0) as i64 });
    }
    shown
}

fn send(pipe: &mut File, kind: u32, content: &Value) -> std::io::Result<()> {
    let text = content.to_string();
    let mut packet = Vec::with_capacity(text.len() + 8);
    packet.extend(kind.to_le_bytes()); packet.extend((text.len() as u32).to_le_bytes()); packet.extend(text.as_bytes());
    pipe.write_all(&packet)
}
fn receive(pipe: &mut File) -> std::io::Result<(u32, Value)> {
    let mut head = [0; 8];
    pipe.read_exact(&mut head)?;
    let number = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("four bytes"));
    if number(4) > 1 << 20 { return Err(std::io::ErrorKind::InvalidData.into()); }
    let mut text = vec![0; number(4) as usize];
    pipe.read_exact(&mut text)?;
    Ok((number(0), serde_json::from_slice(&text).unwrap_or_default()))
}
fn connect(id: &str) -> Option<File> {
    let mut pipe = (0..10).find_map(|number| std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\?\pipe\discord-ipc-{number}")).ok())?;
    send(&mut pipe, 0, &json!({ "v": 1, "client_id": id })).ok()?;
    let (kind, answer) = receive(&mut pipe).ok()?;
    (kind != 2 && answer["evt"] != "ERROR").then_some(pipe)
}
fn set(pipe: &mut File, activity: Option<&Value>) -> std::io::Result<()> {
    let nonce = format!("{:x}", crate::db::now().to_bits());
    let mut arguments = json!({ "pid": std::process::id() });
    if let Some(activity) = activity { arguments["activity"] = activity.clone(); }
    send(pipe, 1, &json!({ "cmd": "SET_ACTIVITY", "args": arguments, "nonce": nonce }))?;
    receive(pipe).map(|_| ())
}

/// Dropping it clears the status.
pub struct Presence(Sender<Option<Value>>);
impl Presence {
    pub fn new(id: String) -> Self { let (sender, wanted) = channel(); std::thread::spawn(move || run(&id, &wanted)); Self(sender) }
    /// None: nothing is playing.
    pub fn show(&self, activity: Option<Value>) { let _ = self.0.send(activity); }
}
fn run(id: &str, wanted: &Receiver<Option<Value>>) {
    let (mut pipe, mut waiting, mut retry): (Option<File>, Option<Option<Value>>, Instant) = (None, None, Instant::now());
    loop {
        match wanted.recv_timeout(Duration::from_secs(if waiting.is_some() { 1 } else { 60 })) {
            Ok(new) => { waiting = Some(new); while let Ok(newer) = wanted.try_recv() { waiting = Some(newer); } }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => { if let Some(pipe) = pipe.as_mut() { let _ = set(pipe, None); } return; }
        }
        if waiting.is_none() { continue; }
        if pipe.is_none() && Instant::now() >= retry { pipe = connect(id); retry = Instant::now() + Duration::from_secs(15); }
        if let Some(open) = pipe.as_mut() { if set(open, waiting.as_ref().and_then(Option::as_ref)).is_ok() { waiting = None; } else { pipe = None; retry = Instant::now() + Duration::from_secs(2); } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn what_discord_shows() {
        let song = Song { title: "A".into(), artist: "Tizio".into(), url: Some("https://youtu.be/fJ9rUzIMcZQ".into()), ..Default::default() };
        let shown = activity(&song, 30.0, 120.0, true, 2.0, 1000.0);
        assert_eq!((shown["details"].as_str(), shown["state"].as_str()), (Some("A "), Some("Tizio")));
        assert_eq!((shown["timestamps"]["start"].as_i64(), shown["timestamps"]["end"].as_i64()), (Some(985_000), Some(1_045_000)));
        assert_eq!(shown["buttons"][0]["url"], "https://www.youtube.com/watch?v=fJ9rUzIMcZQ");
        let paused = activity(&song, 30.0, 120.0, false, 1.0, 1000.0);
        assert!(paused["timestamps"].is_null() && paused["state"] == "In pausa · Tizio");
    }
}

//! Plays a real YouTube video like the app does and prints how it goes: probe_video <runtime folder> <data folder> <height> <video id>...
use sonus::{stream::{Cache, Link}, video::{Audio, Input, Video}, youtube::{HelperPaths, YouTube}};
use std::{sync::Arc, time::{Duration, Instant}};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (runtime, data) = (std::path::PathBuf::from(&a[1]), std::path::PathBuf::from(&a[2]));
    let youtube = YouTube::new(HelperPaths { python: runtime.join("python/python.exe"), script: runtime.join("sonus_youtube.py"), engine: runtime.join("engine"), deno: runtime.join("deno.exe"), cache: data.join("helper") }, data.join("links.json"));
    let cache = Arc::new(Cache::new(data.join("video")).unwrap());
    let height: i64 = a[3].parse().unwrap();
    for id in &a[4..] {
        let begin = Instant::now();
        let found = youtube.resolve(&format!("https://www.youtube.com/watch?v={id}"), false, false).unwrap();
        println!("{id}: resolved {:.1}s, heights {:?}", begin.elapsed().as_secs_f64(), found.videos.iter().map(|video| (video.height, video.codec.clone(), video.fps, video.size >> 20, (video.available_at - sonus::db::now()).round())).collect::<Vec<_>>());
        let Some(video) = found.video(height).cloned() else { println!("no video"); continue };
        let link = Link { url: video.url.clone(), headers: video.headers.clone().into_iter().collect(), extension: "mp4".into(), not_before: video.available_at, piece: 0 };
        let download = cache.download(&format!("video:{id}"), None, Box::new(move |_| Ok(link.clone()))).unwrap();
        let clock = Instant::now();
        let mut offset = 0.0;
        let player = Video::open(Input::Stream(download.clone()), Audio { position: 0.0, rate: 1.0, playing: true }, (1280, 720), 0, || ()).unwrap();
        let (mut first, mut last, mut longest, mut jumped, mut bright) = (None, Instant::now(), 0.0f64, false, 0u64);
        while clock.elapsed() < Duration::from_secs(40) && first.is_none_or(|first: Instant| first.elapsed() < Duration::from_secs(14)) {
            player.follow(Audio { position: clock.elapsed().as_secs_f64() + offset, rate: 1.0, playing: true });
            if let Some(error) = player.error() { println!("  ERROR {error}"); break; }
            if let Some(frame) = player.take_frame() {
                if first.is_none() { first = Some(Instant::now()); println!("  first picture after {:.1}s, {}x{}", clock.elapsed().as_secs_f64(), frame.width, frame.height); } else { longest = longest.max(last.elapsed().as_secs_f64()); }
                last = Instant::now();
                bright = bright.max(frame.pixels.iter().step_by(997).map(|value| *value as u64).sum::<u64>());
                player.recycle(frame);
            }
            if !jumped && first.is_some_and(|first| first.elapsed() > Duration::from_secs(7)) { jumped = true; offset += 60.0; println!("  jump +60s at frame {} (longest gap so far {longest:.2}s)", player.frame_count()); longest = 0.0; }
            std::thread::sleep(Duration::from_millis(4));
        }
        println!("  frames {}, longest gap after the jump {longest:.2}s, last picture {:.2}s ago, not black: {}, downloaded {} KB", player.frame_count(), last.elapsed().as_secs_f64(), bright > 60_000, download.ready() >> 10);
    }
}

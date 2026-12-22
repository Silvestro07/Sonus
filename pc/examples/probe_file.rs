//! Opens video files and says whether pictures arrive: probe_file <file>...
use sonus::video::{Audio, Input, Video};
use std::time::{Duration, Instant};
fn main() { for path in std::env::args().skip(1) {
    let start = Instant::now();
    let video = Video::open(Input::File(path.clone().into()), Audio { position: 0.0, rate: 1.0, playing: true }, (640, 360), 0, || ()).unwrap();
    while start.elapsed() < Duration::from_secs(4) { video.follow(Audio { position: start.elapsed().as_secs_f64(), rate: 1.0, playing: true }); if let Some(error) = video.error() { println!("{path}: ERROR {}", &error[..60.min(error.len())]); break; } std::thread::sleep(Duration::from_millis(5)); }
    println!("{path}: {} frames in {:.1}s", video.frame_count(), start.elapsed().as_secs_f64());
} }

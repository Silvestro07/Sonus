//! Opens a video file and prints what happens: probe_video <file>
use sonus::video::{Audio, Input, Video};
use std::time::{Duration, Instant};
fn main() {
    let path = std::env::args().nth(1).unwrap();
    let start = Instant::now();
    let video = Video::open(Input::File(path.into()), Audio { position: 5.4, rate: 1.0, playing: false }, (320, 180), 0, || ()).unwrap();
    while start.elapsed() < Duration::from_secs(4) {
        if let Some(error) = video.error() { println!("{:.2}s ERROR {error}", start.elapsed().as_secs_f64()); return; }
        if let Some(frame) = video.take_frame() { let middle = (frame.height / 2 * frame.width + frame.width / 2) as usize * 4; println!("{:.2}s {}x{} gray {}", start.elapsed().as_secs_f64(), frame.width, frame.height, frame.pixels[middle]); }
        std::thread::sleep(Duration::from_millis(5));
    }
}

//! Plays a file at zero volume on the real sound card and prints what happens: probe_card <file>
use cpal::traits::{DeviceTrait, HostTrait};
use std::{path::PathBuf, time::{Duration, Instant}};
fn main() {
    let path = PathBuf::from(std::env::args().nth(1).unwrap());
    if let Some(device) = cpal::default_host().default_output_device() { println!("config {:?}", device.default_output_config()); } else { println!("no output device"); }
    let mut engine = sonus::engine::Engine::new();
    engine.set_volume(0.0);
    let start = Instant::now();
    println!("load {:?}", engine.load(Box::new(move || sonus::source::open_file(&path, None)), 0.0, 0.0, 0.0, true));
    for _ in 0..8 { std::thread::sleep(Duration::from_millis(150)); println!("{:.2}s {:?}", start.elapsed().as_secs_f64(), engine.status()); }
    std::process::exit(0);
}

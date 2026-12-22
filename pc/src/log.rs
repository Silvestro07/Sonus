//! log.txt, like 1.x: what "Copia diagnostica" sends. Never contains links with keys or account data.
use std::{fs::File, io::Write, path::Path, sync::{LazyLock, Mutex}, time::Instant};

static FILE: Mutex<Option<File>> = Mutex::new(None);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Starts a new log and keeps the previous one as log.txt.old.
pub fn open(path: &Path) {
    LazyLock::force(&START);
    let _ = std::fs::rename(path, path.with_extension("txt.old"));
    *FILE.lock().unwrap_or_else(|error| error.into_inner()) = File::create(path).ok();
}
pub fn write(text: &str) {
    // A googlevideo link contains the user's IP address
    let clean: Vec<&str> = text.split(' ').map(|word| if word.contains("googlevideo.com") { "<link>" } else { word }).collect();
    let line = format!("{:9.2} {}", START.elapsed().as_secs_f64(), clean.join(" "));
    if cfg!(debug_assertions) { eprintln!("LOG {line}"); }
    if let Some(file) = FILE.lock().unwrap_or_else(|error| error.into_inner()).as_mut() { let _ = writeln!(file, "{line}"); }
}
#[macro_export]
macro_rules! log { ($($part:tt)*) => { $crate::log::write(&format!($($part)*)) } }

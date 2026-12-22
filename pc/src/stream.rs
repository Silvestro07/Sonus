//! Plays a song while it downloads. Finished songs stay in a size-limited cache and start instantly next time.
use crate::net;
use anyhow::{Result, anyhow, bail};
use std::{collections::HashMap, fs::File, io::{self, Read, Seek, SeekFrom}, path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant, SystemTime}};
use symphonia::core::io::MediaSource;

const PIECE: u64 = 10 << 20; // YouTube slows down bigger requests
const JUMP: u64 = 512 << 10;
/// Enough for the first half minute: what preloading takes for a song that may never be played
pub const PREVIEW: u64 = 768 << 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Link {
    pub url: String, pub headers: Vec<(String, String)>, pub extension: String,
    /// YouTube releases the link at this moment (unix seconds): asking earlier only gives an error
    pub not_before: f64,
    /// Bytes per request, and only a little ahead of what is being played. 0 = the whole file, as fast as possible
    pub piece: u64,
}
/// Gives the link; `true` = the previous one was refused, ask YouTube again.
pub type FindLink = Box<dyn Fn(bool) -> Result<Link> + Send>;

#[derive(Default)]
struct State { have: Vec<(u64, u64)>, total: Option<u64>, want: u64, extension: Option<String>, error: Option<String>, complete: bool, limit: Option<u64> }

impl State {
    fn end_from(&self, at: u64) -> u64 { self.have.iter().find(|(start, end)| (*start..*end).contains(&at)).map_or(at, |range| range.1) }
    fn add(&mut self, start: u64, end: u64) {
        self.have.push((start, end));
        self.have.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.have.len());
        for range in self.have.drain(..) {
            match merged.last_mut() { Some(last) if range.0 <= last.1 => last.1 = last.1.max(range.1), _ => merged.push(range) }
        }
        self.have = merged;
    }
    /// The next hole: from where the player reads, then whatever was skipped before it.
    fn next_hole(&self) -> Option<(u64, u64)> {
        let hole = |from: u64| {
            let start = self.end_from(from);
            let stop = self.have.iter().map(|range| range.0).filter(|other| *other > start).min().or(self.total).unwrap_or(u64::MAX);
            (start < self.total.unwrap_or(u64::MAX)).then_some((start, stop.min(start + PIECE)))
        };
        hole(self.want).or_else(|| hole(0))
    }
}

pub struct Download { state: Mutex<State>, changed: Condvar, part: PathBuf, target: PathBuf, readers: AtomicUsize }

impl Download {
    fn lock(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|error| error.into_inner()) }

    fn run(download: Weak<Self>, find: FindLink) {
        let mut link: Option<Link> = None;
        let (mut failures, mut refused) = (0, false);
        loop {
            let Some(this) = download.upgrade() else { return };
            if this.lock().error.is_some() { return; }
            let hole = {
                let state = this.lock();
                if state.limit.is_some_and(|limit| state.end_from(0) >= limit) {
                    // Preloaded enough: wait until somebody really plays it (or everybody forgets it)
                    drop(this.changed.wait_timeout(state, Duration::from_millis(300)));
                    continue;
                }
                state.next_hole()
            };
            if let Some(link) = &link && link.piece > 0 && { let state = this.lock(); state.end_from(state.want) > state.want + 2 * link.piece } {
                drop(this);
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let Some((start, stop)) = hole else { this.finish(); return };
            if let Some(link) = &link && link.not_before > crate::db::now() {
                let left = Duration::from_secs_f64((link.not_before - crate::db::now()).clamp(0.01, 0.2));
                drop(this); // a song skipped meanwhile must be able to go away
                std::thread::sleep(left);
                continue;
            }
            let result = (|| {
                if link.is_none() { link = Some(find(refused)?); }
                let link = link.as_ref().expect("just set");
                this.lock().extension.get_or_insert_with(|| link.extension.clone());
                this.changed.notify_all();
                if link.not_before > crate::db::now() { return Ok(()); }
                this.fetch(link, start, if link.piece > 0 { stop.min(start + link.piece) } else { stop })
            })();
            match result {
                Ok(()) => failures = 0,
                Err(error) => {
                    failures += 1;
                    crate::log!("[Audio] download: {error:#} (tentativo {failures})");
                    let status = error.downcast_ref::<ureq::Error>().and_then(|error| if let ureq::Error::StatusCode(code) = error { Some(*code) } else { None });
                    let expired = matches!(status, Some(403 | 404 | 410));
                    if link.is_none() || failures > 4 || expired && refused {
                        this.lock().error = Some(match status { Some(code) => format!("YouTube ha rifiutato lo streaming ({code})"), None => format!("{error:#}") });
                        this.changed.notify_all();
                        return;
                    }
                    if expired { refused = true; link = None; } else { std::thread::sleep(Duration::from_millis(200 * failures)); }
                }
            }
        }
    }

    fn fetch(&self, link: &Link, start: u64, stop: u64) -> Result<()> {
        let asked = Instant::now();
        let mut request = net::agent().get(&link.url).header("Range", format!("bytes={start}-{}", stop - 1));
        for (name, value) in &link.headers { if !name.eq_ignore_ascii_case("range") && !name.eq_ignore_ascii_case("accept-encoding") { request = request.header(name, value); } }
        let mut response = request.header("Accept-Encoding", "identity").call()?;
        crate::log!("[Audio] risposta {} da {start} in {:.2}s", response.status().as_u16(), asked.elapsed().as_secs_f64());
        let whole = response.status() == 200;
        let length = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()?.rsplit('/').next()?.parse::<u64>().ok());
        let total = if whole { length("content-length") } else { length("content-range") };
        let mut at = if whole { 0 } else { start };
        if let Some(total) = total { self.lock().total = Some(total); self.changed.notify_all(); }
        let file = File::options().write(true).open(&self.part)?;
        let mut reader = response.body_mut().with_config().limit(u64::MAX).reader();
        let mut buffer = vec![0; 64 << 10];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 { break; }
            write_at(&file, &buffer[..count], at)?;
            let mut state = self.lock();
            state.add(at, at + count as u64);
            at += count as u64;
            let (want, have) = (state.want, state.end_from(state.want));
            let missing = have == want && state.total.is_none_or(|total| want < total);
            let paused = state.limit.is_some_and(|limit| state.end_from(0) >= limit);
            drop(state);
            self.changed.notify_all();
            // The listener jumped elsewhere: fetch that part first
            if paused || !whole && missing && (want < at || want > at + JUMP) { return Ok(()); }
            if self.readers.load(Ordering::Relaxed) == 0 && self.lock().limit.is_none() { std::thread::sleep(Duration::from_millis(5)); }
        }
        if whole { let mut state = self.lock(); state.total = Some(at); self.changed.notify_all(); }
        else if at == start { bail!("empty answer"); }
        Ok(())
    }
    fn finish(&self) {
        let mut state = self.lock();
        // Open readers keep working: on Windows Rust opens files so that they can be renamed
        if std::fs::rename(&self.part, self.target.with_extension(file_extension(state.extension.as_deref()))).is_ok() { state.complete = true; }
        self.changed.notify_all();
    }
    /// Bytes ready from the beginning.
    pub fn ready(&self) -> u64 { self.lock().end_from(0) }
    /// Stops everything, also a reader that is waiting.
    pub fn abandon(&self) { self.lock().error.get_or_insert_with(|| "chiuso".into()); self.changed.notify_all(); }
    pub fn failed(&self) -> bool { self.lock().error.is_some() }
    pub fn is_complete(&self) -> bool { self.lock().complete }

    /// Waits only until the first link is known, to tell the decoder which format to expect.
    pub fn extension(&self) -> Result<String> {
        let mut state = self.lock();
        loop {
            if let Some(extension) = &state.extension { return Ok(extension.clone()); }
            if let Some(error) = &state.error { bail!("{error}"); }
            state = self.changed.wait(state).unwrap_or_else(|error| error.into_inner());
        }
    }
    pub fn reader(self: &Arc<Self>) -> Result<Reader> {
        let mut state = self.lock();
        state.limit = None;
        let path = if state.complete { self.target.with_extension(file_extension(state.extension.as_deref())) } else { self.part.clone() };
        let file = File::open(path)?;
        drop(state);
        self.changed.notify_all();
        self.readers.fetch_add(1, Ordering::Relaxed);
        Ok(Reader { download: self.clone(), file, position: 0 })
    }
}
impl Drop for Download { fn drop(&mut self) { let _ = std::fs::remove_file(&self.part); } }

fn file_extension(extension: Option<&str>) -> &str {
    extension.filter(|text| !text.is_empty() && text.len() < 6 && text.bytes().all(|byte| byte.is_ascii_alphanumeric())).unwrap_or("m4a")
}
#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() { let count = file.seek_write(data, at)?; data = &data[count..]; at += count as u64; }
    Ok(())
}

pub struct Reader { download: Arc<Download>, file: File, position: u64 }

impl Read for Reader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut state = self.download.lock();
        let end = loop {
            if state.total.is_some_and(|total| self.position >= total) { return Ok(0); }
            let end = state.end_from(self.position);
            if end > self.position { break end; }
            if let Some(error) = &state.error { return Err(io::Error::other(error.clone())); }
            if Instant::now() > deadline { return Err(io::Error::new(io::ErrorKind::TimedOut, "YouTube non risponde")); }
            state.want = self.position;
            state = self.download.changed.wait_timeout(state, Duration::from_millis(500)).unwrap_or_else(|error| error.into_inner()).0;
        };
        let count = buffer.len().min((end - self.position) as usize);
        state.want = self.position + count as u64;
        drop(state);
        self.file.seek(SeekFrom::Start(self.position))?;
        let count = self.file.read(&mut buffer[..count])?;
        self.position += count as u64;
        Ok(count)
    }
}
impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let base = match to {
            SeekFrom::Start(at) => at as i64,
            SeekFrom::Current(by) => self.position as i64 + by,
            SeekFrom::End(by) => self.byte_len().ok_or_else(|| io::Error::other("unknown length"))? as i64 + by,
        };
        self.position = u64::try_from(base).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.position)
    }
}
impl MediaSource for Reader {
    fn is_seekable(&self) -> bool { true }
    fn byte_len(&self) -> Option<u64> {
        let mut state = self.download.lock();
        let deadline = Instant::now() + Duration::from_secs(20);
        while state.total.is_none() && state.error.is_none() && Instant::now() < deadline {
            state = self.download.changed.wait_timeout(state, Duration::from_millis(500)).unwrap_or_else(|error| error.into_inner()).0;
        }
        state.total
    }
}
impl Drop for Reader { fn drop(&mut self) { self.download.readers.fetch_sub(1, Ordering::Relaxed); } }

/// The songs on disk, plus the ones being downloaded now.
pub struct Cache { folder: PathBuf, active: Mutex<HashMap<String, Weak<Download>>> }

impl Cache {
    pub fn new(folder: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&folder)?;
        for entry in std::fs::read_dir(&folder)?.flatten() {
            if entry.path().extension().is_some_and(|extension| extension == "part") { let _ = std::fs::remove_file(entry.path()); }
        }
        Ok(Self { folder, active: Mutex::default() })
    }
    fn name(key: &str) -> String {
        // FNV-1a twice: stable between versions, unlike the standard hasher
        let hash = |seed: u64| key.bytes().fold(seed, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3));
        format!("{:016x}{:016x}", hash(0xcbf2_9ce4_8422_2325), hash(0x8422_2325_cbf2_9ce4))
    }
    /// The finished file, marked as just used.
    pub fn file(&self, key: &str) -> Option<PathBuf> {
        let name = Self::name(key);
        let path = ["m4a", "webm", "opus", "mp3", "mp4"].iter().map(|extension| self.folder.join(&name).with_extension(extension)).find(|path| path.is_file())?;
        if let Ok(file) = File::options().write(true).open(&path) { let _ = file.set_modified(SystemTime::now()); }
        Some(path)
    }
    /// Starts (or joins) a download. Preloading passes a limit, which ends as soon as someone reads.
    pub fn download(&self, key: &str, limit: Option<u64>, find: FindLink) -> Result<Arc<Download>> {
        let mut active = self.active.lock().unwrap_or_else(|error| error.into_inner());
        active.retain(|_, download| download.strong_count() > 0);
        if let Some(download) = active.get(key).and_then(Weak::upgrade) && download.lock().error.is_none() { return Ok(download); }
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        let target = self.folder.join(Self::name(key));
        let part = self.folder.join(format!("{}-{}.part", Self::name(key), NUMBER.fetch_add(1, Ordering::Relaxed)));
        File::create(&part)?;
        let download = Arc::new(Download { state: Mutex::new(State { limit, ..Default::default() }), changed: Condvar::new(), part, target, readers: AtomicUsize::new(0) });
        active.insert(key.to_owned(), Arc::downgrade(&download));
        let weak = Arc::downgrade(&download);
        std::thread::Builder::new().name("download".into()).spawn(move || Download::run(weak, find)).map_err(|error| anyhow!(error))?;
        Ok(download)
    }
    /// Deletes the songs not played for the longest time until the cache fits.
    pub fn trim(&self, limit_bytes: u64, keep: Option<&Path>) -> Result<()> {
        let mut files: Vec<_> = std::fs::read_dir(&self.folder)?.flatten().filter_map(|entry| {
            let details = entry.metadata().ok()?;
            let path = entry.path();
            (details.is_file() && path.extension()? != "part").then_some((details.modified().ok()?, details.len(), path))
        }).collect();
        files.sort();
        let mut size: u64 = files.iter().map(|file| file.1).sum();
        for (_, length, path) in files {
            if size <= limit_bytes { break; }
            if keep != Some(path.as_path()) && std::fs::remove_file(&path).is_ok() { size -= length; }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Write}, net::TcpListener, sync::atomic::AtomicBool};

    pub(crate) fn content() -> Vec<u8> { (0..3_000_000u32).map(|index| (index.wrapping_mul(2654435761) >> 24) as u8).collect() }

    /// Serves `content()` with ranges. Every third answer stops halfway; `/old` is refused like an expired link.
    fn server(slow: bool) -> (String, Arc<AtomicUsize>) { serve(content(), slow) }
    pub(crate) fn serve(data: Vec<u8>, slow: bool) -> (String, Arc<AtomicUsize>) {
        let data = Arc::new(data);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let sent = Arc::new(AtomicUsize::new(0));
        let counter = sent.clone();
        std::thread::spawn(move || for (number, connection) in listener.incoming().enumerate() {
            let (counter, data) = (counter.clone(), data.clone());
            std::thread::spawn(move || {
                let mut connection = connection.unwrap();
                let mut lines = BufReader::new(connection.try_clone().unwrap()).lines();
                let first = lines.next().unwrap().unwrap();
                let mut range = None;
                for line in lines { let line = line.unwrap().to_ascii_lowercase(); if line.is_empty() { break; } if let Some(value) = line.strip_prefix("range: bytes=") { range = Some(value.to_owned()); } }
                if first.contains("/old") { let _ = connection.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); return; }
                let range = range.unwrap();
                let (start, end) = range.split_once('-').unwrap();
                let (start, end) = (start.parse::<usize>().unwrap(), (end.parse::<usize>().unwrap() + 1).min(data.len()));
                let _ = write!(connection, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nConnection: close\r\n\r\n", end - start, end - 1, data.len());
                let stop = if number % 3 == 1 { start + (end - start) / 2 } else { end };
                for piece in data[start..stop].chunks(32 << 10) {
                    if connection.write_all(piece).is_err() { return; }
                    counter.fetch_add(piece.len(), Ordering::Relaxed);
                    if slow { std::thread::sleep(Duration::from_millis(8)); }
                }
            });
        });
        (address, sent)
    }
    fn link(url: String) -> Link { Link { url, extension: "m4a".into(), ..Default::default() } }

    #[test]
    fn survives_broken_and_expired_links_and_caches() {
        let folder = tempfile::tempdir().unwrap();
        let cache = Cache::new(folder.path().into()).unwrap();
        let (address, _) = server(false);
        let asked_again = Arc::new(AtomicBool::new(false));
        let flag = asked_again.clone();
        let download = cache.download("song", None, Box::new(move |again| { flag.fetch_or(again, Ordering::Relaxed); Ok(link(format!("{address}/{}", if again { "new" } else { "old" }))) })).unwrap();
        let mut data = Vec::new();
        download.reader().unwrap().read_to_end(&mut data).unwrap();
        assert!(data == content() && asked_again.load(Ordering::Relaxed));
        while !download.is_complete() { std::thread::sleep(Duration::from_millis(1)); }
        assert_eq!(std::fs::read(cache.file("song").unwrap()).unwrap(), content());
        drop(download);
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
        cache.trim(1000, None).unwrap();
        assert!(cache.file("song").is_none());
    }
    #[test]
    fn jumping_ahead_does_not_wait_for_the_middle() {
        let folder = tempfile::tempdir().unwrap();
        let cache = Cache::new(folder.path().into()).unwrap();
        let (address, _) = server(true);
        let download = cache.download("song", None, Box::new(move |_| Ok(link(address.clone())))).unwrap();
        let mut reader = download.reader().unwrap();
        let mut buffer = [0; 1000];
        reader.read_exact(&mut buffer).unwrap();
        let start = Instant::now();
        reader.seek(SeekFrom::Start(2_800_000)).unwrap();
        reader.read_exact(&mut buffer).unwrap();
        assert!(start.elapsed() < Duration::from_millis(350), "{:?}", start.elapsed());
        assert_eq!(buffer[..], content()[2_800_000..2_801_000]);
    }
    #[test]
    fn preloading_stops_early_and_continues_when_played() {
        let folder = tempfile::tempdir().unwrap();
        let cache = Cache::new(folder.path().into()).unwrap();
        let (address, sent) = server(true);
        let download = cache.download("song", Some(300_000), Box::new({ let address = address.clone(); move |_| Ok(link(address.clone())) })).unwrap();
        std::thread::sleep(Duration::from_millis(700));
        assert!((300_000..900_000).contains(&sent.load(Ordering::Relaxed)), "{}", sent.load(Ordering::Relaxed));
        let mut data = Vec::new();
        cache.download("song", None, Box::new(|_| bail!("must join the first download"))).unwrap().reader().unwrap().read_to_end(&mut data).unwrap();
        assert!(data == content());
        drop(download);
    }
    #[test]
    fn a_dead_link_is_reported() {
        let folder = tempfile::tempdir().unwrap();
        let cache = Cache::new(folder.path().into()).unwrap();
        let (address, _) = server(false);
        let download = cache.download("song", None, Box::new(move |_| Ok(link(format!("{address}/old"))))).unwrap();
        let error = download.reader().unwrap().read(&mut [0; 10]).unwrap_err();
        assert!(error.to_string().contains("403"), "{error}");
    }
}

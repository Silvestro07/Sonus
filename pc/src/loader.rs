//! Turns a library song into sound as quickly as possible: file, cache, light stream, full stream.
use crate::{db::Song, engine::Opener, source::{Block, Ffmpeg, Native, Source, open_file}, stream::{Cache, Download, PREVIEW}, youtube::YouTube};
use anyhow::Result;
use std::{collections::VecDeque, path::PathBuf, sync::{Arc, Mutex}};

/// What the good version needs on disk before taking over: headers plus enough sound not to stumble
const TAKE_OVER: u64 = 1 << 20;

/// Finds the file a friend in the room sent, waiting for it
pub type Friends = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;
pub struct Loader { pub friends: Mutex<Option<Friends>>,  pub cache: Arc<Cache>, pub youtube: Arc<YouTube>, pub ffmpeg: PathBuf, preloaded: Mutex<VecDeque<(String, Arc<Download>)>> }

fn native(download: Arc<Download>) -> Result<Box<dyn Source>> {
    let extension = download.extension()?;
    Ok(Box::new(Native::open(Box::new(move || Ok(Box::new(download.reader()?))), &extension)?))
}

fn start(cache: &Cache, youtube: &Arc<YouTube>, target: &str, limit: Option<u64>) -> Result<Arc<Download>> {
    let (youtube, name) = (youtube.clone(), target.to_owned());
    cache.download(target, limit, Box::new(move |again| Ok(youtube.resolve(&name, again, limit.is_some())?.link())))
}

/// `roomfile:<number>|<what to look for>`: the file a friend sent, or what to look for on YouTube without it.
fn from_friend(friends: Option<&Friends>, target: String) -> (Option<PathBuf>, String) {
    let Some((number, other)) = target.strip_prefix("roomfile:").and_then(|rest| rest.split_once('|')) else { return (None, target) };
    (friends.and_then(|find| find(number)), other.to_owned())
}

impl Loader {
    pub fn new(cache: Arc<Cache>, youtube: Arc<YouTube>, ffmpeg: PathBuf) -> Self { Self { friends: Mutex::default(), cache, youtube, ffmpeg, preloaded: Mutex::default() } }

    pub fn opener(&self, song: &Song) -> Opener {
        let ffmpeg = self.ffmpeg.clone();
        let Some(target) = song.stream_target().map(str::to_owned) else {
            let path = PathBuf::from(&song.path);
            return Box::new(move || open_file(&path, Some(&ffmpeg)));
        };
        let friends = self.friends.lock().unwrap_or_else(|error| error.into_inner()).clone();
        let (cache, youtube, duration) = (self.cache.clone(), self.youtube.clone(), song.duration);
        Box::new(move || {
            let (friend, target) = from_friend(friends.as_ref(), target);
            if let Some(path) = friend { return open_file(&path, Some(&ffmpeg)); }
            if let Some(path) = cache.file(&target) { return open_file(&path, Some(&ffmpeg)); }
            let download = start(&cache, &youtube, &target, None)?;
            if download.ready() < 64 << 10 {
                let link = youtube.resolve(&target, false, false)?;
                if link.available_at > crate::db::now() + 0.5 && let Some(quick) = link.quick_link() {
                    let light = cache.download(&format!("light:{target}"), None, Box::new(move |again| if again { anyhow::bail!("versione leggera rifiutata") } else { Ok(quick.clone()) }))?;
                    crate::log!("[Audio] parte con la versione leggera");
                    let length = Some(if link.duration > 0.0 { link.duration } else { duration }).filter(|seconds| *seconds > 0.0);
                    let source = Ffmpeg::open_stream(&ffmpeg, Box::new(move || Ok(Box::new(light.reader()?))), length)?;
                    return Ok(Box::new(Upgrading { now: Box::new(source), better: Some(download), at: 0.0, tail: Vec::new() }));
                }
            }
            native(download)
        })
    }

    /// The song as a complete file: its own, the cached one, or fetched now. Blocks, so never on the UI thread.
    pub fn local_file(&self, song: &Song) -> Result<PathBuf> {
        let Some(target) = song.stream_target() else { return Ok(song.path.as_str().into()) };
        let friends = self.friends.lock().unwrap_or_else(|error| error.into_inner()).clone();
        let (friend, target) = from_friend(friends.as_ref(), target.to_owned());
        if let Some(path) = friend { return Ok(path); }
        let target = target.as_str();
        if let Some(path) = self.cache.file(target) { return Ok(path); }
        let download = start(&self.cache, &self.youtube, target, None)?;
        while !download.is_complete() {
            anyhow::ensure!(!download.failed(), "Non riesco a scaricare questa canzone");
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        // The finished file gets its final name a moment after the last byte
        for _ in 0..50 { if let Some(path) = self.cache.file(target) { return Ok(path); } std::thread::sleep(std::time::Duration::from_millis(40)); }
        anyhow::bail!("Non riesco a scaricare questa canzone")
    }

    /// The picture of a YouTube video, ready to be opened. Blocks while the address is looked up, not for the download.
    pub fn video(&self, target: &str, height: i64, limit: Option<u64>) -> Result<crate::video::Input> {
        let name = format!("video{height}:{target}");
        if let Some(path) = self.cache.file(&name) { return Ok(crate::video::Input::File(path)); }
        let found = self.youtube.resolve(target, false, limit.is_some())?;
        anyhow::ensure!(found.video(height).is_some(), "Questa canzone non ha un video");
        let (youtube, target) = (self.youtube.clone(), target.to_owned());
        Ok(crate::video::Input::Stream(self.cache.download(&name, limit, Box::new(move |again| {
            let video = youtube.resolve(&target, again, false)?.video(height).cloned().ok_or_else(|| anyhow::anyhow!("Questa canzone non ha un video"))?;
            Ok(crate::stream::Link { url: video.url, headers: video.headers.into_iter().collect(), extension: "mp4".into(), not_before: video.available_at, piece: 0 })
        }))?))
    }

    /// Gets the next songs ready (link found, waiting time passed, first half minute on disk).
    pub fn preload(&self, songs: &[Song]) {
        if !self.youtube.may_preload() { return; }
        let mut preloaded = self.preloaded.lock().unwrap_or_else(|error| error.into_inner());
        let wanted: Vec<&str> = songs.iter().filter_map(Song::stream_target).filter(|target| !target.starts_with("roomfile:") && self.cache.file(target).is_none()).collect();
        preloaded.retain(|(target, download)| wanted.contains(&target.as_str()) && !download.failed());
        for target in wanted {
            if preloaded.iter().any(|(known, _)| known == target) { continue; }
            if let Ok(download) = start(&self.cache, &self.youtube, target, Some(PREVIEW)) { preloaded.push_back((target.to_owned(), download)); }
        }
    }
}

/// Plays the light version until the good one is there, then continues in it from the same point.
struct Upgrading { now: Box<dyn Source>, better: Option<Arc<Download>>, at: f64, tail: Vec<Block> }

impl Source for Upgrading {
    fn next(&mut self) -> Result<Option<Block>> {
        if let Some(block) = self.tail.pop() { return Ok(Some(block)); }
        if let Some(better) = &self.better {
            if better.failed() { self.better = None; }
            else if better.is_complete() || better.ready() >= TAKE_OVER {
                let better = self.better.take().expect("checked");
                // If anything goes wrong here the light version simply goes on
                if let Ok(mut source) = native(better) && source.seek(self.at).is_ok() && let Ok(Some(mut first)) = source.next() {
                    if let Ok(Some(old)) = self.now.next() && old.rate == first.rate { blend(&old.samples, &mut first.samples); }
                    else { let frames = (first.samples.len() / 2).max(1) as f32; for (index, frame) in first.samples.chunks_exact_mut(2).enumerate() { let gain = (index as f32 / frames * 4.0).min(1.0); frame[0] *= gain; frame[1] *= gain; } }
                    crate::log!("[Audio] versione migliore da {:.1}s", first.start);
                    self.now = source;
                    self.at = first.start;
                    return Ok(Some(first));
                }
            }
        }
        let block = match self.now.next() {
            Ok(Some(block)) => Some(block),
            ended => {
                // The light version stopped before the end of the song: wait for the good one instead of skipping the song
                let finished = self.now.duration().is_some_and(|duration| self.at > duration - 1.0);
                let Some(better) = self.better.take().filter(|_| !finished) else { return ended };
                crate::log!("[Audio] versione leggera interrotta a {:.1}s, aspetto quella completa", self.at);
                self.now = native(better)?;
                if self.at > 0.0 { self.now.seek(self.at)?; }
                self.now.next()?
            }
        };
        if let Some(block) = &block { self.at = block.start + block.samples.len() as f64 / 2.0 / block.rate as f64; }
        Ok(block)
    }
    fn seek(&mut self, seconds: f64) -> Result<()> { self.tail.clear(); self.at = seconds; self.now.seek(seconds) }
    fn duration(&self) -> Option<f64> { self.now.duration() }
}
fn blend(old: &[f32], new: &mut [f32]) {
    let frames = (old.len().min(new.len()) / 2).max(1);
    for (index, (from, to)) in old.chunks_exact(2).zip(new.chunks_exact_mut(2)).enumerate() {
        let mix = index as f32 / frames as f32;
        for side in 0..2 { to[side] = from[side] * (1.0 - mix) + to[side] * mix; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::Engine, youtube::HelperPaths};
    use std::time::{Duration, Instant};

    struct Broken { left: usize }
    impl Source for Broken {
        fn next(&mut self) -> Result<Option<Block>> {
            if self.left == 0 { return Ok(None); }
            self.left -= 1;
            Ok(Some(Block { samples: vec![0.0; 9600], start: (2 - self.left) as f64 * 0.1 - 0.1, rate: 48000 }))
        }
        fn seek(&mut self, _: f64) -> Result<()> { Ok(()) }
        fn duration(&self) -> Option<f64> { Some(6.0) }
    }
    #[test]
    fn a_refused_light_version_waits_for_the_good_one() {
        let Some(media) = std::env::var_os("SONUS_TEST_MEDIA").map(PathBuf::from) else { eprintln!("SKIPPED: no SONUS_TEST_MEDIA"); return };
        let folder = tempfile::tempdir().unwrap();
        let cache = Cache::new(folder.path().into()).unwrap();
        let (address, _) = crate::stream::tests::serve(std::fs::read(media.join("tone.m4a")).unwrap(), false);
        for (left, from) in [(0, 0.0), (2, 0.2)] {
            let (address, opens) = (address.clone(), crate::db::now() + 0.6);
            let better = cache.download(&format!("song{left}"), None, Box::new(move |_| Ok(crate::stream::Link { url: address.clone(), extension: "m4a".into(), not_before: opens, piece: 0, headers: vec![] }))).unwrap();
            let mut source = Upgrading { now: Box::new(Broken { left }), better: Some(better), at: 0.0, tail: Vec::new() };
            for _ in 0..left { source.next().unwrap().unwrap(); }
            let block = source.next().unwrap().expect("the song must go on");
            assert!((block.start - from).abs() < 0.06 && crate::db::now() >= opens, "continued at {}", block.start);
            let mut end = 0.0;
            while let Some(block) = source.next().unwrap() { end = block.start + block.samples.len() as f64 / 2.0 / block.rate as f64; }
            assert!(end > 5.9, "ended at {end}");
        }
    }

    /// The real thing: YouTube -> helper -> cache -> decoder -> sound card (volume zero). Needs SONUS_TEST_HELPER and SONUS_TEST_DENO.
    #[test]
    fn plays_real_songs() {
        let Some(root) = std::env::var_os("SONUS_TEST_HELPER").map(PathBuf::from) else { eprintln!("SKIPPED: no SONUS_TEST_HELPER"); return };
        let folder = tempfile::tempdir().unwrap();
        let youtube = Arc::new(YouTube::new(HelperPaths { python: root.join("py/python.exe"), script: concat!(env!("CARGO_MANIFEST_DIR"), "/helper/sonus_youtube.py").into(),
            engine: root.join("wheels"), deno: std::env::var_os("SONUS_TEST_DENO").unwrap().into(), cache: root.join("bench/cache-helper") }, folder.path().join("links.json")));
        let loader = Loader::new(Arc::new(Cache::new(folder.path().join("audio")).unwrap()), youtube, std::env::var_os("SONUS_TEST_FFMPEG").unwrap().into());
        let song = |id: &str| Song { path: format!("stream:https://www.youtube.com/watch?v={id}"), ..Default::default() };
        loader.youtube.warm_up().unwrap();
        let mut engine = Engine::new();
        engine.set_volume(0.0);
        let mut play = |song: &Song, name: &str, seconds: f64| {
            let start = Instant::now();
            engine.load(loader.opener(song), 0.0, 0.0, 0.0, true).unwrap();
            let mut heard = None;
            loop {
                let status = engine.status();
                if let Some(error) = status.error { panic!("{name}: {error}"); }
                if status.position > 0.02 && heard.is_none() { heard = Some(start.elapsed()); eprintln!("TIME {name}: {:.2}s (length {:.1}s)", start.elapsed().as_secs_f64(), status.duration); }
                if let Some(heard) = heard && start.elapsed() > heard + Duration::from_secs_f64(seconds) {
                    let expected = (start.elapsed() - heard).as_secs_f64();
                    assert!((status.position - expected).abs() < 0.4, "{name}: at {:.2} instead of {expected:.2}", status.position);
                    return;
                }
                assert!(start.elapsed() < Duration::from_secs(20), "{name}: no sound");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (first, next) = (song("60ItHLz5WEA"), song("fJ9rUzIMcZQ"));
        play(&first, "new song, first after opening", 0.2);
        loader.preload(std::slice::from_ref(&next));
        play(&first, "keeps playing through the switch", 9.0);
        assert!(loader.cache.file(first.stream_target().unwrap()).is_some(), "the good version is not in the cache");
        play(&first, "same song again", 0.5);
        play(&next, "next song in the queue (preloaded)", 0.5);
        engine.unload();
    }
}

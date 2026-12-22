//! The download queue: songs become tagged MP3s in the music folder, videos MP4s in its "video" folder.
use crate::{files, matching::{Wanted, ranked}, net, youtube::{Found, YouTube}};
use anyhow::{Context, Result, bail};
use std::{path::{Path, PathBuf}, sync::{Arc, Condvar, Mutex, MutexGuard}};

#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    Song { found: Found, wanted: Option<Wanted>, playlist: Option<i64>, position: Option<i64>, replace: Option<i64>, with_video: bool },
    Video { song: i64, url: String, name: String },
}
impl Task {
    fn key(&self) -> String {
        match self {
            Task::Video { song, url, .. } => format!("video:{song}:{url}"),
            Task::Song { found, wanted: Some(wanted), .. } if found.url.is_empty() => format!("spotify:{}{}", wanted.id, wanted.query()),
            Task::Song { found, .. } => found.url.clone(),
        }
    }
    pub fn title(&self) -> &str {
        match self { Task::Video { name, .. } => name, Task::Song { wanted: Some(wanted), .. } => &wanted.title, Task::Song { found, .. } => &found.title }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage { Queued, Search, Download, Convert, Video, Done, Failed }
impl Stage { pub fn active(self) -> bool { !matches!(self, Stage::Done | Stage::Failed) } }

#[derive(Clone, Debug)]
pub struct Job { pub id: u64, pub task: Task, pub stage: Stage, pub progress: f64, pub error: String }

#[derive(Clone, Debug)]
pub enum Finished {
    Song { path: PathBuf, title: String, artist: String, album: String, duration: f64, cover: Option<PathBuf>, url: String, video: Option<PathBuf>, task: Task },
    Video { song: i64, path: PathBuf, url: String },
}

#[derive(Clone)]
pub struct Options { pub music: PathBuf, pub temp: PathBuf, pub covers: PathBuf, pub ffmpeg: PathBuf, pub audio_quality: String, pub video_height: i64 }

struct Shared { jobs: Mutex<Vec<Job>>, wake: Condvar, youtube: Arc<YouTube>, options: Mutex<Options>, changed: Box<dyn Fn(Option<Finished>) + Send + Sync> }
#[derive(Clone)]
pub struct Downloads(Arc<Shared>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|error| error.into_inner()) }

impl Downloads {
    /// `changed` is called from the download threads: with None when the list changed, with a result when a file is ready.
    pub fn new(youtube: Arc<YouTube>, options: Options, changed: impl Fn(Option<Finished>) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared { jobs: Mutex::default(), wake: Condvar::new(), youtube, options: Mutex::new(options), changed: Box::new(changed) });
        for _ in 0..2 { let shared = shared.clone(); std::thread::spawn(move || shared.work()); }
        Self(shared)
    }
    pub fn set_options(&self, options: Options) { *lock(&self.0.options) = options; }
    pub fn list(&self) -> Vec<Job> { lock(&self.0.jobs).clone() }
    pub fn active(&self) -> usize { lock(&self.0.jobs).iter().filter(|job| job.stage.active()).count() }
    pub fn add(&self, task: Task) {
        {
            let mut jobs = lock(&self.0.jobs);
            let key = task.key();
            if jobs.iter().any(|job| job.stage.active() && job.task.key() == key) { return; }
            let id = jobs.iter().map(|job| job.id).max().unwrap_or(0) + 1;
            jobs.push(Job { id, task, stage: Stage::Queued, progress: 0.0, error: String::new() });
        }
        self.0.wake.notify_one();
        (self.0.changed)(None);
    }
    pub fn retry(&self, id: u64) {
        let task = { let mut jobs = lock(&self.0.jobs); jobs.iter().position(|job| job.id == id && job.stage == Stage::Failed).map(|index| jobs.remove(index).task) };
        if let Some(task) = task { self.add(task); }
    }
    /// Only what has not started yet can be taken back.
    pub fn cancel(&self, id: u64) { lock(&self.0.jobs).retain(|job| job.id != id || job.stage != Stage::Queued); (self.0.changed)(None); }
    pub fn clear_finished(&self) { lock(&self.0.jobs).retain(|job| job.stage.active()); (self.0.changed)(None); }
}

impl Shared {
    fn work(&self) {
        loop {
            let (id, task) = {
                let mut jobs = lock(&self.jobs);
                loop {
                    if let Some(job) = jobs.iter_mut().find(|job| job.stage == Stage::Queued) { job.stage = Stage::Search; break (job.id, job.task.clone()); }
                    jobs = self.wake.wait(jobs).unwrap_or_else(|error| error.into_inner());
                }
            };
            let result = self.run(id, task);
            let (stage, error) = match &result { Ok(_) => (Stage::Done, String::new()), Err(error) => { crate::log!("[Download] {error:#}"); (Stage::Failed, format!("{error:#}")) } };
            if let Some(job) = lock(&self.jobs).iter_mut().find(|job| job.id == id) { (job.stage, job.error, job.progress) = (stage, error, 1.0); }
            (self.changed)(result.ok());
        }
    }
    fn report(&self, id: u64, stage: Stage, progress: f64) {
        if let Some(job) = lock(&self.jobs).iter_mut().find(|job| job.id == id) { (job.stage, job.progress) = (stage, progress); }
        (self.changed)(None);
    }
    fn run(&self, id: u64, task: Task) -> Result<Finished> {
        let options = lock(&self.options).clone();
        match &task {
            Task::Video { song, url, name } => { let path = self.video(id, url, name, &options)?; Ok(Finished::Video { song: *song, path, url: url.clone() }) }
            Task::Song { found, wanted, with_video, .. } => {
                self.report(id, Stage::Search, 0.0);
                let found = match wanted { Some(wanted) if found.url.is_empty() => find_song(&self.youtube, wanted)?.1, _ => found.clone() };
                self.report(id, Stage::Download, 0.0);
                let got = self.youtube.download(&found.url, &options.temp, &format!("dl_{id}_{}", std::process::id()), None, |progress| self.report(id, Stage::Download, progress))?;
                self.report(id, Stage::Convert, 1.0);
                let (artist, title) = match wanted { Some(wanted) => (wanted.artist.clone(), wanted.title.clone()), None => files::split_artist_title(&got.title, &got.channel) };
                let name = files::safe_name(&if artist.is_empty() { title.clone() } else { format!("{artist} - {title}") }, "audio");
                std::fs::create_dir_all(&options.music)?;
                let path = files::unique_path(&options.music, &name, ".mp3");
                let converted = files::to_mp3(&options.ffmpeg, &got.path, &path, &options.audio_quality);
                let _ = std::fs::remove_file(&got.path);
                if let Err(error) = converted { let _ = std::fs::remove_file(&path); return Err(error); }
                let cover = wanted.as_ref().and_then(|wanted| files::save_cover(&options.covers, &net::get_bytes(wanted.image.as_ref()?, 8 << 20).ok()?).ok()).or_else(|| video_cover(&options.covers, &got.video_id));
                let album = wanted.as_ref().map(|wanted| wanted.album.clone()).unwrap_or_default();
                files::write_tags(&path, &title, &artist, &album, cover.as_deref())?;
                let mut video = None;
                if *with_video {
                    // The song is what matters: it stays even when the video fails
                    let stem = path.file_stem().map(|text| text.to_string_lossy().into_owned()).unwrap_or(name);
                    match self.video(id, &found.url, &stem, &options) { Ok(path) => video = Some(path), Err(error) => crate::log!("[Download] video: {error:#}") }
                }
                Ok(Finished::Song { path, title, artist, album, duration: got.duration, cover, url: found.url, video, task })
            }
        }
    }
    fn video(&self, id: u64, url: &str, name: &str, options: &Options) -> Result<PathBuf> {
        self.report(id, Stage::Video, 0.0);
        let folder = options.music.join("video");
        std::fs::create_dir_all(&folder)?;
        let target = files::unique_path(&folder, &files::safe_name(name, "video"), ".mp4");
        let height = options.video_height;
        let format = format!("bestvideo[height<={height}][ext=mp4][vcodec^=avc1]/bestvideo[height<={height}][ext=mp4]/best[height<={height}][ext=mp4]");
        let stem = target.file_stem().context("name")?.to_string_lossy().into_owned();
        Ok(self.youtube.download(url, &folder, &stem, Some(&format), |progress| self.report(id, Stage::Video, progress))?.path)
    }
}

/// The best video for a song known by name, with its points (below `matching::SURE` = to be checked).
pub fn find_song(youtube: &YouTube, wanted: &Wanted) -> Result<(f64, Found)> {
    for query in [format!("{} audio", wanted.query()), wanted.query()] {
        if let Some(best) = ranked(youtube.search(&query, 8)?.entries, wanted).into_iter().next() { return Ok(best); }
    }
    bail!("Nessun risultato su YouTube per \"{}\"", wanted.query())
}

/// Square cover from the video's thumbnail.
pub fn video_cover(covers: &Path, video_id: &str) -> Option<PathBuf> {
    if video_id.len() != 11 || !video_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)) { return None; }
    ["maxresdefault", "hqdefault"].iter().find_map(|name| {
        let picture = net::get_bytes(&format!("https://i.ytimg.com/vi/{video_id}/{name}.jpg"), 8 << 20).ok()?;
        files::save_cover(covers, &files::square_cover(&picture).ok()?).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::HelperPaths;
    use std::{sync::mpsc::channel, time::Duration};

    /// Real search and download. Needs SONUS_TEST_HELPER.
    #[test]
    fn finds_and_downloads_a_song_by_name() {
        let Some(root) = std::env::var_os("SONUS_TEST_HELPER").map(PathBuf::from) else { eprintln!("SKIPPED: no SONUS_TEST_HELPER"); return };
        let folder = tempfile::tempdir().unwrap();
        let place = |name: &str| { let path = folder.path().join(name); std::fs::create_dir_all(&path).unwrap(); path };
        let youtube = Arc::new(YouTube::new(HelperPaths { python: root.join("py/python.exe"), script: concat!(env!("CARGO_MANIFEST_DIR"), "/helper/sonus_youtube.py").into(),
            engine: root.join("wheels"), deno: std::env::var_os("SONUS_TEST_DENO").unwrap().into(), cache: root.join("bench/cache-helper") }, folder.path().join("links.json")));
        let options = Options { music: place("music"), temp: place("temp"), covers: place("covers"), ffmpeg: std::env::var_os("SONUS_TEST_FFMPEG").unwrap().into(), audio_quality: "192".into(), video_height: 360 };
        let (sender, results) = channel();
        let downloads = Downloads::new(youtube, options, move |finished| { if let Some(finished) = finished { let _ = sender.send(finished); } });
        // Big Buck Bunny trailer: Creative Commons, 33 seconds
        let wanted = Wanted { title: "Big Buck Bunny trailer".into(), artist: "Blender".into(), main_artist: "Blender".into(), duration: 33.0, ..Default::default() };
        let task = Task::Song { found: Found::default(), wanted: Some(wanted), playlist: None, position: None, replace: None, with_video: true };
        downloads.add(task.clone());
        downloads.add(task); // twice at once = one download
        assert_eq!(downloads.list().len(), 1);
        let start = std::time::Instant::now();
        while downloads.active() > 0 && start.elapsed() < Duration::from_secs(50) { std::thread::sleep(Duration::from_millis(50)); }
        let job = downloads.list().remove(0);
        assert_eq!(job.stage, Stage::Done, "{}", job.error);
        let Finished::Song { path, cover, video, duration, .. } = results.recv_timeout(Duration::from_secs(1)).unwrap() else { panic!() };
        eprintln!("TIME search + download + video: {:.1}s, {duration}s long", start.elapsed().as_secs_f64());
        let tags = files::read_tags(&path, &folder.path().join("covers"));
        assert!(tags.artist == "Blender" && (tags.duration - duration).abs() < 1.5 && cover.is_some_and(|cover| cover.is_file()));
        assert!(video.is_some_and(|video| video.is_file()));
        assert_eq!(std::fs::read_dir(folder.path().join("temp")).unwrap().count(), 0);
    }
}

//! Talks to the warm helper process and remembers the links it found.
use crate::{db::now, source::quiet, stream::Link};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, io::{BufRead, BufReader, Write}, path::PathBuf, process::{Child, ChildStdin, Stdio},
    sync::{Arc, Mutex, MutexGuard, atomic::{AtomicU64, Ordering}, mpsc::{Receiver, Sender, channel}}, time::{Duration, Instant}};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Video { pub height: i64, pub url: String, pub headers: HashMap<String, String>, pub codec: String, pub fps: f64, pub size: u64, pub available_at: f64 }

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Quick { pub url: String, pub headers: HashMap<String, String>, pub ext: String }

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Resolved {
    pub url: String, pub headers: HashMap<String, String>, pub ext: String, pub size: u64, pub duration: f64, pub title: String,
    pub channel: String, pub video_id: String, pub webpage_url: String, pub videos: Vec<Video>, pub available_at: f64, pub quick: Option<Quick>,
}
impl Resolved {
    pub fn link(&self) -> Link { Link { url: self.url.clone(), headers: self.headers.clone().into_iter().collect(), extension: self.ext.clone(), not_before: self.available_at, piece: 0 } }
    pub fn quick_link(&self) -> Option<Link> {
        self.quick.as_ref().map(|quick| Link { url: quick.url.clone(), headers: quick.headers.clone().into_iter().collect(), extension: quick.ext.clone(), not_before: 0.0, piece: 128 << 10 })
    }
    /// Best H.264 video up to `height`: every graphics card decodes it, so it costs almost no CPU.
    pub fn video(&self, height: i64) -> Option<&Video> {
        self.videos.iter().filter(|video| video.height <= height).max_by_key(|video| (video.codec.starts_with("avc1"), video.height))
    }
    fn expires(&self) -> f64 {
        let end = self.url.split(['?', '&', '/']).collect::<Vec<_>>().windows(2)
            .find_map(|pair| pair[0].strip_prefix("expire=").map(str::to_owned).or_else(|| (pair[0] == "expire").then(|| pair[1].to_owned())))
            .or_else(|| self.url.rsplit("expire=").next().filter(|_| self.url.contains("expire=")).map(str::to_owned));
        end.and_then(|text| text.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<f64>().ok()).unwrap_or(0.0) - 20.0 * 60.0
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Found { pub id: String, pub title: String, pub channel: String, pub duration: f64, pub views: Option<i64>, pub url: String }
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchResult { pub playlist: Option<String>, pub entries: Vec<Found> }
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Downloaded { pub path: PathBuf, pub title: String, pub channel: String, pub duration: f64, pub video_id: String }

pub struct HelperPaths { pub python: PathBuf, pub script: PathBuf, pub engine: PathBuf, pub deno: PathBuf, pub cache: PathBuf }

struct Process { child: Child, input: ChildStdin }
type Waiting = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

pub struct YouTube {
    paths: HelperPaths, process: Mutex<Option<Process>>, waiting: Waiting, number: AtomicU64,
    links: Mutex<HashMap<String, Resolved>>, links_file: PathBuf, busy: Mutex<HashMap<String, Arc<Mutex<()>>>>, quiet_until: Mutex<Option<Instant>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|error| error.into_inner()) }

impl YouTube {
    pub fn new(paths: HelperPaths, links_file: PathBuf) -> Self {
        let mut links: HashMap<String, Resolved> = std::fs::read(&links_file).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
        links.retain(|_, link| link.expires() > now());
        Self { paths, process: Mutex::default(), waiting: Waiting::default(), number: AtomicU64::new(1), links: Mutex::new(links), links_file, busy: Mutex::default(), quiet_until: Mutex::default() }
    }
    /// Starts the helper ahead of time, so the first song does not wait for it.
    pub fn warm_up(&self) -> Result<()> { self.ensure(&mut lock(&self.process)) }

    fn ensure(&self, process: &mut Option<Process>) -> Result<()> {
        if let Some(running) = process && running.child.try_wait()?.is_none() { return Ok(()); }
        let mut child = quiet(&self.paths.python).arg("-I").arg(&self.paths.script).arg(&self.paths.engine).arg(&self.paths.deno).arg(&self.paths.cache)
            .env("PYTHONIOENCODING", "utf-8").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("motore YouTube")?;
        let (input, output) = (child.stdin.take().context("stdin")?, child.stdout.take().context("stdout")?);
        if let Some(messages) = child.stderr.take() {
            std::thread::spawn(move || for line in BufReader::new(messages).lines().map_while(Result::ok) { crate::log!("{line}"); });
        }
        let waiting = self.waiting.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                let Some(id) = message["id"].as_u64() else { continue };
                let mut waiting = lock(&waiting);
                if message.get("progress").is_some() { if let Some(sender) = waiting.get(&id) { let _ = sender.send(message); } }
                else if let Some(sender) = waiting.remove(&id) { let _ = sender.send(message); }
            }
            // The helper ended: everybody who waits gets an error instead of waiting forever
            lock(&waiting).clear();
        });
        *process = Some(Process { child, input });
        Ok(())
    }
    fn ask(&self, mut request: Value) -> Result<Receiver<Value>> {
        let id = self.number.fetch_add(1, Ordering::Relaxed);
        request["id"] = id.into();
        let mut line = serde_json::to_vec(&request)?;
        line.push(b'\n');
        let mut process = lock(&self.process);
        self.ensure(&mut process)?;
        let (sender, receiver) = channel();
        lock(&self.waiting).insert(id, sender);
        let running = process.as_mut().context("motore YouTube")?;
        if let Err(error) = running.input.write_all(&line).and_then(|_| running.input.flush()) { lock(&self.waiting).remove(&id); *process = None; return Err(error.into()); }
        Ok(receiver)
    }
    fn answer<T: for<'a> Deserialize<'a>>(&self, receiver: &Receiver<Value>, timeout: Duration, progress: &mut dyn FnMut(f64)) -> Result<T> {
        loop {
            let mut message = receiver.recv_timeout(timeout).map_err(|_| anyhow!("Il motore YouTube non risponde"))?;
            if let Some(value) = message.get("progress") { progress(value.as_f64().unwrap_or(0.0)); continue; }
            if let Some(error) = message.get("error") {
                if message["botCheck"] == true {
                    // Asking more would only make it worse: preloading pauses, and the user is told why
                    *lock(&self.quiet_until) = Some(Instant::now() + Duration::from_secs(30 * 60));
                    return Err(anyhow!("YouTube chiede di confermare che non sei un bot. Aspetta qualche minuto e riprova."));
                }
                return Err(anyhow!("{}", error.as_str().unwrap_or("errore")));
            }
            return Ok(serde_json::from_value(message["ok"].take())?);
        }
    }
    pub fn may_preload(&self) -> bool { lock(&self.quiet_until).is_none_or(|until| Instant::now() > until) }

    pub fn cached(&self, target: &str) -> Option<Resolved> { lock(&self.links).get(target).filter(|link| link.expires() > now()).cloned() }

    /// The link of a song. The same song asked twice at once (preloaded, then played) is looked up only once.
    pub fn resolve(&self, target: &str, again: bool, later: bool) -> Result<Resolved> {
        let target = target.trim();
        let gate = lock(&self.busy).entry(target.to_owned()).or_default().clone();
        let _turn = lock(&gate);
        if !again && let Some(link) = self.cached(target) { return Ok(link); }
        let start = Instant::now();
        let receiver = self.ask(json!({"op": "resolve", "target": target, "later": later}))?;
        let link: Resolved = self.answer(&receiver, Duration::from_secs(60), &mut |_| ()).inspect_err(|error| crate::log!("[YouTube] {target}: {error} ({:.1}s)", start.elapsed().as_secs_f64()))?;
        crate::log!("[YouTube] {target} trovato in {:.1}s, attesa {:.1}s, versione leggera: {}", start.elapsed().as_secs_f64(), (link.available_at - now()).max(0.0), link.quick.is_some());
        crate::net::warm(&link.url);
        {
            let mut links = lock(&self.links);
            if links.len() > 400 { links.retain(|_, link| link.expires() > now() + 3600.0); }
            if !link.webpage_url.is_empty() { links.insert(link.webpage_url.clone(), link.clone()); }
            links.insert(target.to_owned(), link.clone());
        }
        let mut busy = lock(&self.busy);
        if busy.len() > 200 { busy.retain(|_, gate| Arc::strong_count(gate) > 1); }
        Ok(link)
    }
    pub fn save_links(&self) -> Result<()> {
        let text = serde_json::to_vec(&*lock(&self.links))?;
        let temporary = self.links_file.with_extension("tmp");
        std::fs::write(&temporary, text)?;
        Ok(std::fs::rename(temporary, &self.links_file)?)
    }
    /// Words, a video link or a playlist link.
    pub fn search(&self, query: &str, limit: i64) -> Result<SearchResult> {
        self.answer(&self.ask(json!({"op": "search", "query": query, "limit": limit}))?, Duration::from_secs(90), &mut |_| ())
    }
    /// A public Spotify playlist, album or song.
    pub fn spotify(&self, url: &str) -> Result<crate::web::Playlist> { self.answer(&self.ask(json!({"op": "spotify", "url": url}))?, Duration::from_secs(120), &mut |_| ()) }
    pub fn download(&self, target: &str, folder: &std::path::Path, name: &str, format: Option<&str>, mut progress: impl FnMut(f64)) -> Result<Downloaded> {
        self.answer(&self.ask(json!({"op": "download", "target": target, "folder": folder, "name": name, "format": format}))?, Duration::from_secs(600), &mut progress)
    }
}
impl Drop for YouTube {
    fn drop(&mut self) {
        let _ = self.save_links();
        if let Some(process) = lock(&self.process).take() {
            drop(process.input); // the helper closes itself (and Deno) when its input ends
            let mut child = process.child;
            for _ in 0..40 { if matches!(child.try_wait(), Ok(Some(_))) { return; } std::thread::sleep(Duration::from_millis(25)); }
            let _ = child.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_expiry_and_prefers_h264() {
        let far = now() + 7200.0;
        let mut link = Resolved { url: format!("https://x.googlevideo.com/videoplayback?expire={far:.0}&ei=1"), ..Default::default() };
        assert!((link.expires() - far + 1200.0).abs() < 2.0);
        link.url = format!("https://x.googlevideo.com/videoplayback/expire/{far:.0}/ei/1");
        assert!((link.expires() - far + 1200.0).abs() < 2.0);
        let video = |height, codec: &str| Video { height, codec: codec.into(), ..Default::default() };
        link.videos = vec![video(360, "avc1.4d"), video(720, "avc1.4d"), video(720, "av01"), video(1080, "avc1.64")];
        assert_eq!((link.video(720).unwrap().height, link.video(720).unwrap().codec.as_str()), (720, "avc1.4d"));
    }

}

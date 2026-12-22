//! The connection rooms and shared playlists use: codes, encryption with a key made from the code, and the Sonus server.
//! Everything here must stay as 1.x and Android do it.
use anyhow::{Result, ensure};
use rumqttc::v5::{Client, Event, MqttOptions, mqttbytes::{QoS, v5::{ConnectReturnCode, LastWill, Packet, PublishProperties}}};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::{Read, Write}, sync::{Arc, Mutex, MutexGuard, Weak}, time::Duration};

const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const MAX_PAYLOAD: u64 = 2 << 20;
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind { Room, Playlist }

pub fn random<const N: usize>() -> [u8; N] { let mut bytes = [0; N]; getrandom::fill(&mut bytes).expect("Windows gives random numbers"); bytes }
pub fn random_name(length: usize) -> String { random::<16>().iter().map(|byte| format!("{byte:02x}")).collect::<String>()[..length].to_owned() }
pub fn make_code(kind: Kind) -> String {
    let letters: String = random::<8>().iter().map(|byte| ALPHABET[*byte as usize % ALPHABET.len()] as char).collect();
    format!("{}-{}-{}", if kind == Kind::Room { "SONUS" } else { "SONUSP" }, &letters[..4], &letters[4..])
}
/// A code or a sonus:// link, in any case and with extra spaces.
pub fn parse_code(text: &str) -> Option<(Kind, String)> {
    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new("(SONUSP|SONUS)-([A-Z0-9]{4})-([A-Z0-9]{4})").expect("pattern"));
    let clean = text.split_whitespace().collect::<String>().to_uppercase();
    let found = PATTERN.captures(&clean)?;
    if !found[2].bytes().chain(found[3].bytes()).all(|letter| ALPHABET.contains(&letter)) { return None; }
    Some((if &found[1] == "SONUSP" { Kind::Playlist } else { Kind::Room }, found[0].to_owned()))
}
pub fn link_for(code: &str) -> String { format!("sonus://join/{code}") }

pub struct Mac { inner: Sha256, outer: Sha256 }
impl Mac {
    /// HMAC-SHA256; every key here has at most 64 bytes.
    pub fn new(key: &[u8]) -> Self {
        let mut block = [0u8; 64];
        block[..key.len()].copy_from_slice(key);
        Self { inner: Sha256::new_with_prefix(block.map(|byte| byte ^ 0x36)), outer: Sha256::new_with_prefix(block.map(|byte| byte ^ 0x5C)) }
    }
    pub fn update(&mut self, data: &[u8]) { self.inner.update(data); }
    pub fn finish(mut self) -> [u8; 32] { self.outer.update(self.inner.finalize()); self.outer.finalize().into() }
    fn of(&self, parts: &[&[u8]]) -> [u8; 32] { let mut mac = Self { inner: self.inner.clone(), outer: self.outer.clone() }; for part in parts { mac.update(part); } mac.finish() }
}
/// Takes the same time wherever the difference is.
pub fn same(first: &[u8], second: &[u8]) -> bool { first.len() == second.len() && first.iter().zip(second).fold(0, |sum, (a, b)| sum | (a ^ b)) == 0 }

/// Without the code nobody can read or forge these messages.
pub struct CodeBox { encryption: [u8; 32], mac: [u8; 32], pub topic: String, kind: Kind }
impl CodeBox {
    pub fn new(code: &str) -> Self {
        let base = Mac::new(code.as_bytes());
        let mut keys = [[0u8; 32]; 2];
        for (index, key) in keys.iter_mut().enumerate() {
            let mut last = base.of(&[b"sonus-v1", &(index as u32 + 1).to_be_bytes()]);
            *key = last;
            for _ in 1..20000 { last = base.of(&[&last]); for (sum, byte) in key.iter_mut().zip(last) { *sum ^= byte; } }
        }
        let kind = if code.starts_with("SONUSP-") { Kind::Playlist } else { Kind::Room };
        let name: String = Sha256::digest(format!("topic:{code}")).iter().map(|byte| format!("{byte:02x}")).collect();
        Self { encryption: keys[0], mac: keys[1], topic: format!("sonus/v1/{}/{}", if kind == Kind::Playlist { "p" } else { "r" }, &name[..24]), kind }
    }
    fn mix(&self, nonce: &[u8], data: &mut [u8]) {
        for (counter, block) in data.chunks_mut(32).enumerate() {
            let stream = Sha256::new().chain_update(self.encryption).chain_update(nonce).chain_update((counter as u64).to_be_bytes()).finalize();
            for (byte, key) in block.iter_mut().zip(stream) { *byte ^= key; }
        }
    }
    pub fn seal(&self, message: &Value) -> Vec<u8> {
        let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        let mut data = zip.write_all(message.to_string().as_bytes()).and_then(|_| zip.finish()).expect("memory");
        let nonce = random::<16>();
        self.mix(&nonce, &mut data);
        [&[1][..], &nonce, &Mac::new(&self.mac).of(&[&nonce, &data])[..16], &data].concat()
    }
    pub fn open(&self, sealed: &[u8]) -> Option<Value> {
        if sealed.len() < 33 || sealed[0] != 1 { return None; }
        let (nonce, mac, mut data) = (&sealed[1..17], &sealed[17..33], sealed[33..].to_vec());
        if !same(mac, &Mac::new(&self.mac).of(&[nonce, &data])[..16]) { return None; }
        self.mix(nonce, &mut data);
        let mut text = Vec::new();
        flate2::read::ZlibDecoder::new(&*data).take(MAX_PAYLOAD + 1).read_to_end(&mut text).ok()?;
        (text.len() as u64 <= MAX_PAYLOAD).then(|| serde_json::from_slice(&text).ok()).flatten()
    }
    fn properties(&self) -> PublishProperties { PublishProperties { message_expiry_interval: Some(if self.kind == Kind::Playlist { 180 } else { 2 } * 24 * 3600), ..Default::default() } }
}

pub enum News { Connected(bool), Message { code: String, topic: String, content: Option<Value> } }
type Key = (String, String);
#[derive(Default)]
struct Inner { boxes: HashMap<String, (Arc<CodeBox>, String)>, kept: HashMap<Key, Vec<u8>>, unsent: HashMap<Key, Vec<u8>>, will: Option<Key>, client: Option<Client>, turn: u64, running: bool, connected: bool, server: usize, error: String }
/// One connection to the Sonus server; it comes back by itself and uses the web port where the normal one is blocked.
pub struct Link { inner: Mutex<Inner>, again: bool, news: Box<dyn Fn(News) + Send + Sync> }

impl Link {
    /// `again`: what stays on the server is sent once more after every connection (rooms, not playlists).
    pub fn new(again: bool, news: impl Fn(News) + Send + Sync + 'static) -> Arc<Self> { Arc::new(Self { inner: Mutex::default(), again, news: Box::new(news) }) }
    fn lock(&self) -> MutexGuard<'_, Inner> { self.inner.lock().unwrap_or_else(|error| error.into_inner()) }
    pub fn connected(&self) -> bool { self.lock().connected }
    pub fn running(&self) -> bool { self.lock().running }
    pub fn unsent(&self) -> bool { !self.lock().unsent.is_empty() }
    pub fn problem(&self) -> String { self.lock().error.clone() }

    pub fn start(self: &Arc<Self>) {
        let mut inner = self.lock();
        if inner.running { return; }
        inner.running = true;
        inner.turn += 1;
        let (turn, link) = (inner.turn, Arc::downgrade(self));
        std::thread::spawn(move || run(&link, turn));
    }
    pub fn stop(&self) {
        let mut inner = self.lock();
        inner.running = false;
        inner.turn += 1;
        let was = std::mem::take(&mut inner.connected);
        if let Some(client) = inner.client.take() { let _ = client.try_disconnect(); }
        drop(inner);
        if was { (self.news)(News::Connected(false)); }
    }
    pub fn watch(&self, code: &str, topics: &str) {
        let sealed = Arc::new(CodeBox::new(code));
        let mut inner = self.lock();
        if inner.connected && let Some(client) = &inner.client { let _ = client.try_subscribe(format!("{}/{topics}", sealed.topic), QoS::AtLeastOnce); }
        inner.boxes.insert(code.to_owned(), (sealed, topics.to_owned()));
    }
    pub fn unwatch(&self, code: &str) {
        let mut inner = self.lock();
        inner.kept.retain(|key, _| key.0 != code);
        inner.unsent.retain(|key, _| key.0 != code);
        if let Some((sealed, topics)) = inner.boxes.remove(code) && inner.connected && let Some(client) = &inner.client { let _ = client.try_unsubscribe(format!("{}/{topics}", sealed.topic)); }
    }
    /// What the server empties if this app disappears.
    pub fn set_will(&self, will: Option<Key>) { self.lock().will = will; }
    /// `keep`: stays on the server for who comes later.
    pub fn publish(&self, code: &str, topic: &str, message: &Value, keep: bool) {
        let mut inner = self.lock();
        let Some((sealed, _)) = inner.boxes.get(code).cloned() else { return };
        let (data, key) = (sealed.seal(message), (code.to_owned(), topic.to_owned()));
        if keep && self.again { inner.kept.insert(key.clone(), data.clone()); }
        let sent = inner.connected && inner.client.as_ref().is_some_and(|client| send(client, &sealed, topic, data.clone(), keep));
        if !sent && keep && !self.again { inner.unsent.insert(key, data); }
    }
    pub fn clear(&self, code: &str, topic: &str) {
        let mut inner = self.lock();
        let key = (code.to_owned(), topic.to_owned());
        inner.kept.remove(&key);
        inner.unsent.remove(&key);
        if inner.connected && let (Some((sealed, _)), Some(client)) = (inner.boxes.get(code), &inner.client) { let _ = client.try_publish(format!("{}/{topic}", sealed.topic), QoS::AtLeastOnce, true, Vec::new()); }
    }
    fn arrived(&self, topic: &str, data: &[u8]) {
        let found = self.lock().boxes.iter().find_map(|(code, (sealed, _))| Some((code.clone(), sealed.clone(), topic.strip_prefix(&sealed.topic)?.strip_prefix('/')?.to_owned())));
        let Some((code, sealed, topic)) = found else { return };
        let content = sealed.open(data);
        if content.is_some() || data.is_empty() { (self.news)(News::Message { code, topic, content }); }
    }
}
fn send(client: &Client, sealed: &CodeBox, topic: &str, data: Vec<u8>, keep: bool) -> bool {
    let topic = format!("{}/{topic}", sealed.topic);
    if keep { client.try_publish_with_properties(topic, QoS::AtLeastOnce, true, data, sealed.properties()) } else { client.try_publish(topic, QoS::AtLeastOnce, false, data) }.is_ok()
}
fn options(server: usize) -> MqttOptions {
    static CRYPTO: std::sync::Once = std::sync::Once::new();
    CRYPTO.call_once(|| { let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default(); });
    let host = env!("SONUS_BROKER_HOST");
    let id = format!("sonus-{}", random_name(16));
    let mut options = if server % 2 == 0 { MqttOptions::new(id, host, env!("SONUS_BROKER_PORT").parse().expect("port")) } else { MqttOptions::new(id, format!("wss://{host}:{}/mqtt", env!("SONUS_BROKER_WEBSOCKET_PORT")), env!("SONUS_BROKER_WEBSOCKET_PORT").parse().expect("port")) };
    options.set_transport(if server % 2 == 0 { rumqttc::Transport::tls_with_default_config() } else { rumqttc::Transport::wss_with_default_config() });
    options.set_credentials(env!("SONUS_BROKER_USERNAME"), env!("SONUS_BROKER_PASSWORD"));
    options.set_keep_alive(Duration::from_secs(30));
    options.set_clean_start(true);
    options.set_connection_timeout(8);
    options.set_max_packet_size(Some(MAX_PAYLOAD as u32));
    options
}
/// Belongs to one start(): it ends when the link is stopped or forgotten.
fn run(weak: &Weak<Link>, turn: u64) {
    let mut failures = 0;
    loop {
        let Some(link) = weak.upgrade() else { return };
        let mut connection = {
            let mut inner = link.lock();
            if inner.turn != turn { return; }
            let mut options = options(inner.server);
            if let Some((code, topic)) = &inner.will && let Some((sealed, _)) = inner.boxes.get(code) { options.set_last_will(LastWill::new(format!("{}/{topic}", sealed.topic), Vec::new(), QoS::AtLeastOnce, true, None)); }
            let (client, connection) = Client::new(options, 400);
            inner.client = Some(client);
            connection
        };
        drop(link);
        let mut worked = false;
        for event in connection.iter() {
            let Some(link) = weak.upgrade() else { return };
            if link.lock().turn != turn { if !matches!(event, Ok(Event::Outgoing(rumqttc::Outgoing::Disconnect)) | Err(_)) { continue; } return; }
            match event {
                Ok(Event::Incoming(Packet::ConnAck(answer))) => {
                    if answer.code != ConnectReturnCode::Success { link.lock().error = format!("{:?}", answer.code); break; }
                    worked = true;
                    failures = 0;
                    {
                        let mut inner = link.lock();
                        inner.connected = true;
                        inner.error.clear();
                        let mut waiting = std::mem::take(&mut inner.unsent);
                        if link.again { waiting.extend(inner.kept.clone()); }
                        let Some(client) = &inner.client else { return };
                        for (sealed, topics) in inner.boxes.values() { let _ = client.try_subscribe(format!("{}/{topics}", sealed.topic), QoS::AtLeastOnce); }
                        for ((code, topic), data) in waiting { if let Some((sealed, _)) = inner.boxes.get(&code) { send(client, sealed, &topic, data, true); } }
                    }
                    crate::log!("[Link] connesso");
                    (link.news)(News::Connected(true));
                }
                Ok(Event::Incoming(Packet::Publish(message))) => link.arrived(&String::from_utf8_lossy(&message.topic), &message.payload),
                Ok(_) => {}
                Err(error) => { link.lock().error = error.to_string(); break; }
            }
        }
        let Some(link) = weak.upgrade() else { return };
        let was = {
            let mut inner = link.lock();
            if inner.turn != turn { return; }
            inner.client = None;
            crate::log!("[Link] {}", if inner.error.is_empty() { "connessione chiusa" } else { &inner.error });
            if !worked { failures += 1; if failures % 2 == 0 { inner.server += 1; } }
            std::mem::take(&mut inner.connected)
        };
        if was { (link.news)(News::Connected(false)); }
        drop(link);
        std::thread::sleep(Duration::from_millis(if worked { 700 } else { 500 << failures.min(5) }));
    }
}

/// Songs of the user for friends in the room: a new key for every file, so the hosts only ever see unreadable bytes.
pub mod parcels {
    use super::*;
    use base64::{Engine, prelude::BASE64_STANDARD};
    use sha3::{Shake256, digest::{ExtendableOutput, Update, XofReader}};
    use std::{fs::File, path::{Path, PathBuf}};
    const MAGIC: &[u8; 4] = b"SMF1";
    const BLOCK: usize = 1 << 20;
    const LARGEST: u64 = 300 << 20;

    fn mix(key: &[u8], nonce: &[u8], index: u64, block: &mut [u8]) {
        let mut state = Shake256::default();
        for part in [key, nonce, &index.to_be_bytes()] { state.update(part); }
        let mut stream = vec![0; block.len()];
        XofReader::read(&mut state.finalize_xof(), &mut stream);
        for (byte, key) in block.iter_mut().zip(stream) { *byte ^= key; }
    }
    fn hex(bytes: &[u8]) -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() }
    /// Returns the sealed bytes, the key and the fingerprint of the original.
    pub fn seal(path: &Path) -> Result<(Vec<u8>, String, String)> {
        ensure!(path.metadata()?.len() < LARGEST, "file troppo grande");
        let mut data = std::fs::read(path)?;
        let (key, nonce, sha) = (random::<32>(), random::<16>(), hex(&Sha256::digest(&data)));
        for (index, block) in data.chunks_mut(BLOCK).enumerate() { mix(&key, &nonce, index as u64, block); }
        let mac = Mac::new(&key).of(&[&nonce, &data]);
        Ok(([&MAGIC[..], &nonce, &mac, &data].concat(), BASE64_STANDARD.encode(key), sha))
    }
    pub fn open(sealed: &[u8], key: &str, sha: &str) -> Result<Vec<u8>> {
        let key = BASE64_STANDARD.decode(key)?;
        ensure!(sealed.len() >= 52 && &sealed[..4] == MAGIC && key.len() == 32, "file non valido");
        let (nonce, mac, mut data) = (&sealed[4..20], &sealed[20..52], sealed[52..].to_vec());
        ensure!(same(mac, &Mac::new(&key).of(&[nonce, &data])), "file danneggiato o chiave sbagliata");
        for (index, block) in data.chunks_mut(BLOCK).enumerate() { mix(&key, nonce, index as u64, block); }
        ensure!(hex(&Sha256::digest(&data)) == sha, "file diverso da quello atteso");
        Ok(data)
    }
    pub fn valid(info: &Value) -> bool {
        let text = |key: &str| info[key].as_str().unwrap_or_default();
        text("sha").len() == 64 && text("sha").bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) && text("url").starts_with("https://") && !text("key").is_empty()
    }
    fn post(url: &str, fields: &[(&str, &str)], name: &str, data: &[u8]) -> Result<String> {
        let border = format!("----Sonus{}", random_name(32));
        let mut body = Vec::with_capacity(data.len() + 600);
        for (key, value) in fields { write!(body, "--{border}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n")?; }
        write!(body, "--{border}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"sonus.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n")?;
        body.extend_from_slice(data);
        write!(body, "\r\n--{border}--\r\n")?;
        Ok(crate::net::agent().post(url).config().timeout_global(Some(Duration::from_secs(300))).build().header("Content-Type", &format!("multipart/form-data; boundary={border}")).send(&body[..])?.into_body().read_to_string()?.trim().to_owned())
    }
    /// To a free host that deletes the file by itself; the next one if it refuses.
    pub fn upload(data: &[u8]) -> Result<String> {
        let mut problems = Vec::new();
        for host in ["litterbox", "tmpfiles", "uguu"] {
            let link = match host {
                "litterbox" => post("https://litterbox.catbox.moe/resources/internals/api.php", &[("reqtype", "fileupload"), ("time", "1h")], "fileToUpload", data),
                "tmpfiles" => post("https://tmpfiles.org/api/v1/upload", &[], "file", data).and_then(|text| Ok(serde_json::from_str::<Value>(&text)?["data"]["url"].as_str().unwrap_or_default().replace("http://", "https://").replace("https://tmpfiles.org/", "https://tmpfiles.org/dl/"))),
                _ => post("https://uguu.se/upload", &[], "files[]", data).and_then(|text| Ok(serde_json::from_str::<Value>(&text)?["files"][0]["url"].as_str().unwrap_or_default().to_owned())),
            };
            match link { Ok(link) if link.starts_with("https://") => return Ok(link), Ok(_) => problems.push(format!("{host}: ?")), Err(error) => problems.push(format!("{host}: {error}")) }
        }
        anyhow::bail!(problems.join(" | "))
    }
    /// The friend's file, in a folder that is emptied after an hour without listening.
    pub fn fetch(folder: &Path, info: &Value) -> Result<PathBuf> {
        ensure!(valid(info), "file della stanza non valido");
        let sha = info["sha"].as_str().unwrap_or_default();
        let extension = info["ext"].as_str().and_then(|text| text.strip_prefix('.')).filter(|text| text.len() <= 5 && text.bytes().all(|byte| byte.is_ascii_alphanumeric())).unwrap_or("mp3");
        let path = folder.join(format!("{}.{extension}", &sha[..40]));
        if path.is_file() { let _ = File::open(&path).and_then(|file| file.set_modified(std::time::SystemTime::now())); return Ok(path); }
        std::fs::create_dir_all(folder)?;
        let data = open(&crate::net::agent().get(info["url"].as_str().unwrap_or_default()).config().timeout_global(Some(Duration::from_secs(120))).build().call()?.into_body().with_config().limit(LARGEST).read_to_vec()?, info["key"].as_str().unwrap_or_default(), sha)?;
        crate::config::write_whole(&path, &data)?;
        Ok(path)
    }
    pub fn clean(folder: &Path, playing: Option<&Path>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let old = entry.metadata().and_then(|data| data.modified()).ok().and_then(|time| time.elapsed().ok()).is_some_and(|age| age.as_secs() > 3600);
            if old && playing != Some(&*entry.path()) { let _ = std::fs::remove_file(entry.path()); }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::{Engine, prelude::BASE64_STANDARD};
    /// Written by the 1.x code itself (tests/data).
    pub fn old() -> Value { serde_json::from_str(include_str!("../tests/data/rooms_1x.json")).unwrap() }
    #[test]
    fn speaks_like_1x() {
        let (old, sealed) = (old(), CodeBox::new("SONUS-ABCD-2345"));
        assert_eq!((sealed.topic.as_str(), CodeBox::new("SONUSP-ABCD-2345").topic.as_str()), (old["box"]["topic"].as_str().unwrap(), old["ptopic"].as_str().unwrap()));
        let mut data = BASE64_STANDARD.decode(old["box"]["sealed"].as_str().unwrap()).unwrap();
        assert_eq!(sealed.open(&data).unwrap(), old["box"]["message"]);
        assert_eq!(sealed.open(&sealed.seal(&old["box"]["message"])).unwrap(), old["box"]["message"]);
        data[40] ^= 1;
        assert!(sealed.open(&data).is_none() && CodeBox::new("SONUS-ABCD-2346").open(&sealed.seal(&Value::Null)).is_none());
    }
    #[test]
    fn codes_and_links() {
        assert_eq!(parse_code(" sonus://join/sonus-abcd-2345 "), Some((Kind::Room, "SONUS-ABCD-2345".into())));
        assert_eq!(parse_code("SONUSP-ABCD-2345").unwrap().0, Kind::Playlist);
        assert!(parse_code("SONUS-ABC1-2345").is_none() && parse_code("ciao").is_none());
        let code = make_code(Kind::Playlist);
        assert_eq!(parse_code(&link_for(&code)), Some((Kind::Playlist, code)));
    }
    #[test]
    fn songs_for_friends() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.mp3");
        std::fs::write(&path, vec![7u8; 2_500_000]).unwrap();
        let (mut sealed, key, sha) = parcels::seal(&path).unwrap();
        assert_eq!(parcels::open(&sealed, &key, &sha).unwrap(), std::fs::read(&path).unwrap());
        sealed[100] ^= 1;
        assert!(parcels::open(&sealed, &key, &sha).is_err());
        // The file sealed by 1.x, when it is there (it is too big for the repository)
        if let Ok(sealed) = std::env::var("SONUS_TEST_PARCEL").map(|path| std::fs::read(path).unwrap()) {
            let file = &old()["file"];
            assert_eq!(parcels::open(&sealed, file["key"].as_str().unwrap(), file["sha"].as_str().unwrap()).unwrap().len(), 1_280_000);
        }
    }
    /// Real server, only when asked: two apps in the same room, on both ports.
    #[test]
    fn two_apps_meet_online() {
        if std::env::var_os("SONUS_TEST_ROOMS").is_none() { return; }
        let code = make_code(Kind::Room);
        for server in [0, 1] {
            let (sender, arrived) = std::sync::mpsc::channel();
            let first = Link::new(true, |_| {});
            let second = Link::new(true, move |news| { if let News::Message { topic, content, .. } = news { let _ = sender.send((topic, content)); } });
            for link in [&first, &second] { link.lock().server = server; link.watch(&code, "#"); }
            first.set_will(Some((code.clone(), "presence/a".into())));
            first.publish(&code, "state", &serde_json::json!({ "version": 1, "text": "è".repeat(300_000) }), true);
            first.start();
            let start = std::time::Instant::now();
            while !first.connected() { assert!(start.elapsed().as_secs() < 20, "{}", first.problem()); std::thread::sleep(Duration::from_millis(20)); }
            eprintln!("server {server}: connected in {:?}", start.elapsed());
            std::thread::sleep(Duration::from_millis(500));
            second.start();
            let (topic, content) = arrived.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!((topic.as_str(), content.unwrap()["version"].as_i64()), ("state", Some(1)));
            let sent = std::time::Instant::now();
            first.publish(&code, "msg", &serde_json::json!({ "type": "ping" }), false);
            assert_eq!(arrived.recv_timeout(Duration::from_secs(10)).unwrap().0, "msg");
            eprintln!("message in {:?}", sent.elapsed());
            first.clear(&code, "state");
            assert_eq!(arrived.recv_timeout(Duration::from_secs(10)).unwrap(), ("state".into(), None));
            first.stop();
            second.stop();
            std::thread::sleep(Duration::from_millis(400));
        }
    }
}

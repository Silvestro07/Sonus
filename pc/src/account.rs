//! Accounts: a name and a password keep playlists, favourites and listening time the same on every PC.
//! The password stays here: the server gets a key made from it, and data locked with a key it never sees.
use crate::{db::{Database, now}, link::random, room::{Track, now_ms, shared::{self, Look}}, versions};
use anyhow::{Result, anyhow, bail};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, aead::{Aead, Payload}};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::{BTreeMap, HashMap, HashSet}, io::{Read, Write}, path::Path, time::Duration};
use unicode_normalization::UnicodeNormalization;

const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const LARGEST: u64 = 64 << 20;

/// What is kept on this PC once signed in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Account { pub name: String, pub token: String, pub key: [u8; 32], #[serde(default)] pub seen: i64 }
/// Why the server said no: "wrong", "name_taken", "too_many", "signed_out", "changed"...
#[derive(Debug)]
pub struct Refused { pub code: String, pub wait: i64 }
impl std::fmt::Display for Refused { fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(out, "account: {}", self.code) } }
impl std::error::Error for Refused {}

// ---------- keys ----------
struct Keys { login: String, lock: [u8; 32] }
fn spaced(name: &str) -> String { name.split_whitespace().collect::<Vec<_>>().join(" ") }
/// Slow on purpose, so that a stolen database does not give away passwords.
fn keys(name: &str, secret: &str) -> Result<Keys> {
    use sha2::Digest;
    let salt = sha2::Sha256::digest(format!("sonus-account-1:{}", spaced(name).nfkc().collect::<String>().to_lowercase()));
    let settings = argon2::Params::new(64 * 1024, 3, 1, Some(64)).map_err(|error| anyhow!("{error}"))?;
    let mut out = [0u8; 64];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, settings).hash_password_into(secret.nfkc().collect::<String>().as_bytes(), &salt, &mut out).map_err(|error| anyhow!("{error}"))?;
    Ok(Keys { login: BASE64_STANDARD.encode(&out[..32]), lock: out[32..].try_into()? })
}
pub fn make_recovery() -> String { random::<20>().chunks(5).map(|part| part.iter().map(|byte| ALPHABET[*byte as usize % 32] as char).collect::<String>()).collect::<Vec<_>>().join("-") }
fn recovery_text(code: &str) -> String { code.to_uppercase().chars().filter(char::is_ascii_alphanumeric).collect() }
fn seal(key: &[u8; 32], label: &str, data: &[u8]) -> Result<String> {
    let nonce = random::<24>();
    let locked = XChaCha20Poly1305::new(key.into()).encrypt(&nonce.into(), Payload { msg: data, aad: label.as_bytes() }).map_err(|_| anyhow!("encryption"))?;
    Ok(BASE64_STANDARD.encode([&nonce[..], &locked].concat()))
}
fn open(key: &[u8; 32], label: &str, text: &str) -> Result<Vec<u8>> {
    let data = BASE64_STANDARD.decode(text)?;
    if data.len() < 24 { bail!("data too short"); }
    let nonce: [u8; 24] = data[..24].try_into()?;
    XChaCha20Poly1305::new(key.into()).decrypt(&nonce.into(), Payload { msg: &data[24..], aad: label.as_bytes() }).map_err(|_| anyhow!("data that this account cannot open"))
}
fn seal_content(key: &[u8; 32], id: &str, content: &Value) -> Result<String> {
    let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    zip.write_all(content.to_string().as_bytes())?;
    seal(key, id, &zip.finish()?)
}
fn open_content(key: &[u8; 32], id: &str, text: &str) -> Result<Value> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(&*open(key, id, text)?).take(LARGEST).read_to_end(&mut out)?;
    Ok(serde_json::from_slice(&out)?)
}
/// Locked by Windows for this user: a copied settings file does not open the account.
pub fn protect(data: &[u8], locked: bool) -> Result<Vec<u8>> {
    use windows::Win32::{Foundation::{HLOCAL, LocalFree}, Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData}};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: both blobs live for the whole call; Windows allocates the result, which is copied and freed here
    unsafe {
        if locked { CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)? } else { CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)? }
        let copy = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(copy)
    }
}

// ---------- the server ----------
fn ask(server: &str, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> Result<Value> {
    let url = format!("{}/{path}", server.trim_end_matches('/'));
    let mut request = ureq::http::Request::builder().method(method).uri(url).header("content-type", "application/json");
    if let Some(token) = token { request = request.header("authorization", format!("Bearer {token}")); }
    let request = crate::net::agent().configure_request(request.body(body.map(Value::to_string).unwrap_or_default())?).http_status_as_error(false).timeout_global(Some(Duration::from_secs(60))).build();
    let mut answer = crate::net::agent().run(request)?;
    let status = answer.status();
    let value: Value = serde_json::from_slice(&answer.body_mut().with_config().limit(LARGEST).read_to_vec()?).unwrap_or_default();
    if status.is_success() { return Ok(value); }
    Err(Refused { code: value["error"].as_str().unwrap_or("server").to_owned(), wait: value["wait"].as_i64().unwrap_or(0) }.into())
}
fn word(value: &Value, key: &str) -> Result<String> { value[key].as_str().map(str::to_owned).ok_or_else(|| anyhow!("answer without {key}")) }
/// The data key locked twice, by the password and by a new recovery code: (what the server keeps, the code).
fn locks(name: &str, password: &str, key: &[u8; 32]) -> Result<(Value, String)> {
    let code = make_recovery();
    let (mine, spare) = (keys(name, password)?, keys(name, &recovery_text(&code))?);
    Ok((json!({ "key": mine.login, "box": seal(&mine.lock, "key", key)?, "recovery": spare.login, "recoveryBox": seal(&spare.lock, "key", key)? }), code))
}
/// Returns the account and its recovery code, shown only now.
pub fn register(server: &str, name: &str, password: &str) -> Result<(Account, String)> {
    let (name, key) = (spaced(name), random::<32>());
    let (mut body, code) = locks(&name, password, &key)?;
    body["name"] = name.as_str().into();
    let answer = ask(server, "POST", "register", None, Some(&body))?;
    Ok((Account { name: word(&answer, "name")?, token: word(&answer, "token")?, key, seen: 0 }, code))
}
pub fn login(server: &str, name: &str, password: &str) -> Result<Account> {
    let mine = keys(name, password)?;
    let answer = ask(server, "POST", "login", None, Some(&json!({ "name": spaced(name), "key": mine.login })))?;
    let key = open(&mine.lock, "key", &word(&answer, "box")?)?.try_into().map_err(|_| anyhow!("wrong key size"))?;
    Ok(Account { name: word(&answer, "name")?, token: word(&answer, "token")?, key, seen: 0 })
}
/// A new password (and code), proven with the old password or the recovery code.
pub fn renew(server: &str, name: &str, old: &str, recovering: bool, password: &str) -> Result<(Account, String)> {
    let secret = if recovering { recovery_text(old) } else { old.to_owned() };
    let mine = keys(name, &secret)?;
    let proof = json!({ "name": spaced(name), "key": mine.login });
    let answer = ask(server, "POST", if recovering { "recover" } else { "login" }, None, Some(&proof))?;
    let key: [u8; 32] = open(&mine.lock, "key", &word(&answer, "box")?)?.try_into().map_err(|_| anyhow!("wrong key size"))?;
    let (next, code) = locks(name, password, &key)?;
    let mut body = proof;
    body["with"] = if recovering { "recovery" } else { "login" }.into();
    body["next"] = next;
    let answer = ask(server, "POST", "renew", None, Some(&body))?;
    Ok((Account { name: word(&answer, "name")?, token: word(&answer, "token")?, key, seen: 0 }, code))
}
pub fn erase(server: &str, name: &str, password: &str) -> Result<()> { let body = json!({ "name": spaced(name), "key": keys(name, password)?.login }); ask(server, "POST", "erase", None, Some(&body)).map(drop) }

pub struct Doc { pub id: String, pub version: i64, pub content: Option<Value> }
impl Account {
    pub fn logout(&self, server: &str) -> Result<()> { ask(server, "POST", "logout", Some(&self.token), Some(&json!({}))).map(drop) }
    /// What changed since the last time: (documents, new "seen", there is more).
    pub fn pull(&self, server: &str) -> Result<(Vec<Doc>, i64, bool)> {
        let answer = ask(server, "GET", &format!("docs?since={}", self.seen), Some(&self.token), None)?;
        let mut seen = self.seen;
        let docs = answer["docs"].as_array().into_iter().flatten().map(|doc| {
            seen = seen.max(doc["seq"].as_i64().unwrap_or(0));
            let id = doc["id"].as_str().unwrap_or_default().to_owned();
            let content = open_content(&self.key, &id, doc["data"].as_str().unwrap_or_default()).inspect_err(|error| crate::log!("[Account] {error:#}")).ok();
            Doc { version: doc["version"].as_i64().unwrap_or(0), content, id }
        }).collect();
        Ok((docs, seen, answer["more"] == true))
    }
    /// The new version, or None when another PC changed it first.
    pub fn put(&self, server: &str, doc: &Doc) -> Result<Option<i64>> {
        let data = seal_content(&self.key, &doc.id, doc.content.as_ref().unwrap_or(&Value::Null))?;
        match ask(server, "PUT", &format!("docs/{}", doc.id), Some(&self.token), Some(&json!({ "version": doc.version, "data": data }))) {
            Ok(answer) => Ok(answer["version"].as_i64()),
            Err(error) if error.downcast_ref::<Refused>().is_some_and(|refused| refused.code == "changed") => Ok(None),
            Err(error) => Err(error),
        }
    }
}

// ---------- the library ----------
#[derive(Default)]
struct Known { version: i64, content: Option<Value>, playlist: Option<i64> }
fn number(value: &Value, key: &str) -> f64 { value[key].as_f64().unwrap_or(0.0) }
/// The last time somebody touched this version.
fn touched(value: &Value) -> f64 { value["tracks"].as_object().into_iter().flatten().map(|(_, track)| number(track, "addedAt")).chain(value["removed"].as_object().into_iter().flatten().filter_map(|(_, when)| when.as_f64())).chain([number(value, "metaAt"), number(value, "orderAt")]).fold(0.0, f64::max) }
fn favorites(db: &Database, previous: Option<&Value>) -> Result<(Value, Vec<(String, i64)>)> {
    let songs: Vec<(String, i64)> = db.favorites()?.iter().map(|song| (Track::of(song).key, song.id)).collect();
    let mut tracks: BTreeMap<String, Track> = BTreeMap::new();
    for song in db.favorites()? { let track = Track::of(&song); tracks.entry(track.key.clone()).or_insert(track); }
    Ok((shared::build(&Look { name: String::new(), description: String::new(), cover: String::new() }, &tracks.into_iter().collect::<Vec<_>>(), previous, now_ms()), songs))
}
impl Database {
    fn known(&self, id: &str) -> Result<Option<Known>> { Ok(self.connection.query_row("SELECT version, content, playlistId FROM syncDocs WHERE id=?", [id], |row| Ok(Known { version: row.get(0)?, content: row.get::<_, Option<String>>(1)?.and_then(|text| serde_json::from_str(&text).ok()), playlist: row.get(2)? })).optional()?) }
    fn remember(&self, id: &str, version: i64, content: Option<&Value>, playlist: Option<i64>) -> Result<()> { self.connection.execute("INSERT OR REPLACE INTO syncDocs (id, version, content, playlistId) VALUES (?,?,?,?)", params![id, version, content.map(Value::to_string), playlist])?; Ok(()) }
    /// Another account, or none: what came from other PCs and the notes about the server go away. Playlists and favourites stay.
    pub fn forget_account(&self) -> Result<()> { Ok(self.connection.execute_batch("DELETE FROM syncDocs; DELETE FROM listens WHERE device IS NOT NULL;")?) }

    /// Joins a version from the server with this library. True when something changed here.
    pub fn take_doc(&mut self, covers: &Path, device: &str, doc: &Doc) -> Result<bool> {
        let known = self.known(&doc.id)?;
        if known.as_ref().is_some_and(|known| known.version >= doc.version) { return Ok(false); }
        let Some(content) = &doc.content else { return Ok(false) };
        let known = known.unwrap_or_default();
        let (kind, rest) = doc.id.split_once(':').unwrap_or((&doc.id, ""));
        match kind {
            "favorites" => {
                let (mine, songs) = favorites(self, known.content.as_ref())?;
                let merged = shared::merge(&mine, content);
                for (key, song) in &songs { if merged["tracks"].get(key).is_none() { self.set_favorite(*song, false)?; } }
                let have: HashSet<&str> = songs.iter().map(|song| song.0.as_str()).collect();
                for (key, track) in merged["tracks"].as_object().into_iter().flatten() {
                    if !have.contains(key.as_str()) && let Ok(track) = serde_json::from_value::<Track>(track.clone()) { let song = versions::song_for(self, &track)?; self.set_favorite(song, true)?; }
                }
                self.remember(&doc.id, doc.version, Some(content), None)?;
            }
            "order" => {
                let mut statement = self.connection.prepare_cached("SELECT id, playlistId FROM syncDocs WHERE playlistId IS NOT NULL")?;
                let places: HashMap<String, i64> = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                drop(statement);
                let mut order: Vec<i64> = content["order"].as_array().into_iter().flatten().filter_map(|id| places.get(id.as_str()?)).copied().collect();
                for playlist in self.playlists()? { if !order.contains(&playlist.id) { order.push(playlist.id); } }
                self.order_playlists(&order)?;
                self.remember(&doc.id, doc.version, Some(content), None)?;
            }
            "playlist" => {
                // The player may be changing the same playlist right now
                self.connection.execute_batch("BEGIN IMMEDIATE")?;
                let done = self.take_playlist(covers, doc, content, known);
                self.connection.execute_batch(if done.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
                done?
            }
            "listens" => {
                let Some((from, month)) = rest.split_once(':') else { return Ok(false) };
                // My own: what this PC counted is right
                if from == device { self.remember(&doc.id, doc.version, None, None)?; return Ok(false); }
                let transaction = self.connection.transaction()?;
                transaction.execute("DELETE FROM listens WHERE device=? AND strftime('%Y-%m', startedAt, 'unixepoch')=?", params![from, month])?;
                {
                    let mut statement = transaction.prepare_cached("INSERT INTO listens (title, artist, startedAt, listenedMs, plays, estimated, device, songId) VALUES (?1,?2,?3,?4,?5,?6,?7,(SELECT id FROM songs WHERE lower(title)=lower(?1) AND lower(artist)=lower(?2) ORDER BY hidden LIMIT 1))")?;
                    for row in content["rows"].as_array().into_iter().flatten() { statement.execute(params![row[0].as_str().unwrap_or_default(), row[1].as_str().unwrap_or_default(), row[2].as_f64().unwrap_or(0.0), row[3].as_i64().unwrap_or(0), row[4].as_i64().unwrap_or(1), row[5].as_i64().unwrap_or(0), from])?; }
                }
                transaction.commit()?;
                self.remember(&doc.id, doc.version, None, None)?;
            }
            _ => return Ok(false), // from a newer Sonus
        }
        Ok(true)
    }
    fn take_playlist(&mut self, covers: &Path, doc: &Doc, content: &Value, known: Known) -> Result<()> {
        let playlists = self.playlists()?;
        let local = known.playlist.filter(|id| playlists.iter().any(|playlist| playlist.id == *id));
        if let Some(deleted) = content["deleted"].as_f64() {
            // Deleted elsewhere, unless it was changed here after that
            if let Some(id) = local {
                let changed = known.content.as_ref().and_then(|last| Some(!shared::same(&versions::of(self, id, Some(last))?, last)));
                if changed == Some(true) && versions::of(self, id, known.content.as_ref()).is_some_and(|mine| touched(&mine) > deleted) { return self.remember(&doc.id, doc.version, Some(content), Some(id)); }
                self.delete_playlist(id)?;
            }
            return self.remember(&doc.id, doc.version, Some(content), None);
        }
        // Deleted here and not yet told: it stays deleted
        if known.playlist.is_some() && local.is_none() { return self.remember(&doc.id, doc.version, Some(content), known.playlist); }
        let name = content["name"].as_str().unwrap_or_default();
        let id = match local {
            Some(id) => id,
            None => {
                // The same playlist made on both PCs before the account becomes one
                let linked: HashSet<i64> = { let mut statement = self.connection.prepare_cached("SELECT playlistId FROM syncDocs WHERE playlistId IS NOT NULL AND version>0")?; statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()? };
                match playlists.iter().find(|playlist| playlist.name.to_lowercase() == name.to_lowercase() && !linked.contains(&playlist.id)) { Some(playlist) => playlist.id, None => self.create_playlist(name, "", None)? }
            }
        };
        self.connection.execute("DELETE FROM syncDocs WHERE playlistId=? AND id<>?", params![id, doc.id])?;
        let last = known.content.filter(|last| last["deleted"].is_null());
        let mine = versions::of(self, id, last.as_ref());
        let empty = local.is_none() && mine.as_ref().is_none_or(|mine| mine["tracks"].as_object().is_none_or(serde_json::Map::is_empty));
        let merged = match &mine { Some(mine) if !empty => shared::merge(mine, content), _ => shared::public(content) };
        let cover = mine.as_ref().and_then(|mine| mine["cover"].as_str()).unwrap_or_default().to_owned();
        versions::apply(self, covers, id, &merged, &cover)?;
        if let Some(code) = content["share"].as_str() && !self.shared_playlists()?.iter().any(|shared| shared.0 == id || shared.1 == code) { self.set_shared(id, code, &merged)?; }
        let mut stored = shared::public(content);
        // The cover I already have written needs no new picture
        if merged["cover"] == content["cover"] { stored["_coverSource"] = self.playlists()?.into_iter().find(|playlist| playlist.id == id).and_then(|playlist| playlist.cover).unwrap_or_default().into(); }
        self.remember(&doc.id, doc.version, Some(&stored), Some(id))
    }

    /// What the server does not have yet.
    pub fn new_docs(&mut self, device: &str) -> Result<Vec<Doc>> {
        let mut out = Vec::new();
        let shares: HashMap<i64, String> = self.shared_playlists()?.into_iter().map(|(id, code, _)| (id, code)).collect();
        let rows: Vec<(String, i64)> = { let mut statement = self.connection.prepare_cached("SELECT id, playlistId FROM syncDocs WHERE playlistId IS NOT NULL")?; statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()? };
        let mut names: HashMap<i64, String> = rows.into_iter().map(|(id, playlist)| (playlist, id)).collect();
        let mut order = Vec::new();
        for playlist in self.playlists()? {
            let id = match names.remove(&playlist.id) { Some(id) => id, None => { let id = format!("playlist:{}", crate::link::random_name(16)); self.remember(&id, 0, None, Some(playlist.id))?; id } };
            order.push(id.clone());
            let known = self.known(&id)?.unwrap_or_default();
            let last = known.content.filter(|last| last["deleted"].is_null());
            let Some(mut mine) = versions::of(self, playlist.id, last.as_ref()) else { continue };
            // A shared playlist still waiting for its first version is not worth sending
            if let Some(code) = shares.get(&playlist.id) { if mine["order"].as_array().is_none_or(Vec::is_empty) && last.is_none() { continue; } mine["share"] = code.as_str().into(); }
            if last.is_none_or(|last| !shared::same(&last, &mine)) { out.push(Doc { id, version: known.version, content: Some(mine) }); }
        }
        for id in names.into_values() {
            let known = self.known(&id)?.unwrap_or_default();
            if known.version == 0 { self.connection.execute("DELETE FROM syncDocs WHERE id=?", [&id])?; continue; }
            out.push(Doc { id, version: known.version, content: Some(json!({ "deleted": now_ms() })) });
        }
        let known = self.known("order")?.unwrap_or_default();
        if known.content.as_ref().is_none_or(|last| last["order"] != json!(order)) && !order.is_empty() { out.push(Doc { id: "order".into(), version: known.version, content: Some(json!({ "order": order })) }); }
        let known = self.known("favorites")?.unwrap_or_default();
        let mine = favorites(self, known.content.as_ref())?.0;
        if known.content.as_ref().map_or_else(|| mine["tracks"].as_object().is_some_and(|tracks| !tracks.is_empty()), |last| !shared::same(last, &mine)) { out.push(Doc { id: "favorites".into(), version: known.version, content: Some(mine) }); }
        out.extend(self.new_listens(device)?);
        Ok(out)
    }
    /// One document for every month listened on this PC.
    fn new_listens(&self, device: &str) -> Result<Vec<Doc>> {
        let mut statement = self.connection.prepare_cached("SELECT strftime('%Y-%m', startedAt, 'unixepoch'), COUNT(*), SUM(listenedMs), SUM(plays) FROM listens WHERE device IS NULL AND listenedMs>0 GROUP BY 1")?;
        let months: Vec<(String, Value)> = statement.query_map([], |row| Ok((row.get(0)?, json!([row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?]))))?.collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for (month, sum) in months {
            let id = format!("listens:{device}:{month}");
            let known = self.known(&id)?.unwrap_or_default();
            if known.content.as_ref().is_some_and(|last| last["sum"] == sum) { continue; }
            let mut statement = self.connection.prepare_cached("SELECT title, artist, startedAt, listenedMs, plays, estimated FROM listens WHERE device IS NULL AND listenedMs>0 AND strftime('%Y-%m', startedAt, 'unixepoch')=? ORDER BY startedAt")?;
            let rows: Vec<Value> = statement.query_map([&month], |row| Ok(json!([row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, f64>(2)?, row.get::<_, i64>(3)?, row.get::<_, i64>(4)?, row.get::<_, i64>(5)?])))?.collect::<rusqlite::Result<_>>()?;
            out.push(Doc { id, version: known.version, content: Some(json!({ "sum": sum, "rows": rows })) });
        }
        Ok(out)
    }
    /// The server has it now.
    pub fn sent_doc(&self, doc: &Doc, version: i64) -> Result<()> {
        let content = doc.content.clone().unwrap_or_default();
        // For the listens only the sum is needed to notice the next change
        let kept = if doc.id.starts_with("listens:") { json!({ "sum": content["sum"] }) } else { content };
        let playlist = if kept["deleted"].is_null() { self.known(&doc.id)?.and_then(|known| known.playlist) } else { None };
        self.remember(&doc.id, version, Some(&kept), playlist)
    }
    /// Listens from other PCs find their song when it is added later.
    pub fn link_listens(&self) -> Result<()> { self.connection.execute("UPDATE listens SET songId=(SELECT id FROM songs s WHERE lower(s.title)=lower(listens.title) AND lower(s.artist)=lower(listens.artist) ORDER BY hidden LIMIT 1) WHERE songId IS NULL AND device IS NOT NULL", [])?; Ok(()) }
}

/// Everything in one go, for tests and for the background: gets, joins, sends. Returns true when the library changed.
pub fn sync(server: &str, account: &mut Account, db: &std::sync::Mutex<Database>, covers: &Path, device: &str) -> Result<bool> {
    let db = || db.lock().unwrap_or_else(|error| error.into_inner());
    let mut changed = false;
    for _ in 0..4 {
        loop {
            let (docs, seen, more) = account.pull(server)?;
            // The order needs its playlists first
            for wanted in [false, true] { for doc in docs.iter().filter(|doc| (doc.id == "order") == wanted) { changed |= db().take_doc(covers, device, doc)?; } }
            account.seen = seen;
            if !more { break; }
        }
        let docs = db().new_docs(device)?;
        let mut again = false;
        for doc in &docs { match account.put(server, doc)? { Some(version) => db().sent_doc(doc, version)?, None => again = true } }
        if !again { break; }
    }
    if changed { db().link_listens()?; }
    crate::log!("[Account] sincronizzato alle {}", now() as i64);
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Paths, db::NewSong};
    use std::sync::Mutex;
    fn library(folder: &Path) -> (Mutex<Database>, std::path::PathBuf) { let paths = Paths { data: folder.to_owned() }; paths.create().unwrap(); (Mutex::new(Database::open(&paths).unwrap()), paths.covers()) }
    fn song(db: &Mutex<Database>, title: &str) -> i64 { db.lock().unwrap().add_song(&NewSong { path: &format!("C:/none/{title}.mp3"), title, artist: "Tests", album: "", duration: 60.0, cover: None, source: "file", url: None, hidden: false }).unwrap() }
    fn look(db: &Mutex<Database>) -> (Vec<(String, Vec<String>)>, Vec<String>) {
        let db = db.lock().unwrap();
        (db.playlists().unwrap().iter().map(|playlist| (playlist.name.clone(), db.entries(playlist.id).unwrap().into_iter().map(|entry| entry.song.title).collect())).collect(), db.favorites().unwrap().into_iter().map(|song| song.title).collect())
    }
    /// SONUS_TEST_ACCOUNTS=http://127.0.0.1:8787 with server/local.js running
    #[test]
    fn two_pcs_stay_the_same() {
        let Ok(server) = std::env::var("SONUS_TEST_ACCOUNTS") else { return };
        let refused = |result: Result<Account>| result.err().and_then(|error| error.downcast::<Refused>().ok()).map(|refused| refused.code).unwrap_or_default();
        let name = format!("Prova {}", crate::link::random_name(6));
        let (mut one, code) = register(&server, &name, "una password").unwrap();
        assert_eq!(register(&server, &name.to_uppercase(), "un'altra").err().unwrap().downcast::<Refused>().unwrap().code, "name_taken");
        assert_eq!((refused(login(&server, &name, "sbagliata")), refused(login(&server, "Nessuno così", "sbagliata"))), ("wrong".into(), "wrong".into()));
        let mut two = login(&server, &name.to_lowercase(), "una password").unwrap();
        assert_eq!((one.key, &one.name), (two.key, &two.name));

        let folder = tempfile::tempdir().unwrap();
        let ((a, covers_a), (b, covers_b)) = (library(&folder.path().join("a")), library(&folder.path().join("b")));
        let both = |one: &mut Account, two: &mut Account| { sync(&server, one, &a, &covers_a, "aaaa").unwrap(); sync(&server, two, &b, &covers_b, "bbbb").unwrap(); sync(&server, one, &a, &covers_a, "aaaa").unwrap(); assert_eq!(look(&a), look(&b)); };
        let songs: Vec<i64> = ["Uno", "Due", "Tre"].map(|title| song(&a, title)).into();
        {
            let mut db = a.lock().unwrap();
            let id = db.create_playlist("Viaggio", "", None).unwrap(); db.add_to_playlist(id, &songs).unwrap();
            db.create_playlist("Solo di A", "", None).unwrap();
            db.set_favorite(songs[0], true).unwrap();
            let listen = db.start_listen(songs[1]).unwrap(); db.add_listened(listen, 90_000).unwrap();
        }
        // The same playlist already existed on B with another song: they become one
        let other = song(&b, "Quattro");
        { let mut db = b.lock().unwrap(); let id = db.create_playlist("viaggio", "", None).unwrap(); db.add_to_playlist(id, &[other]).unwrap(); db.set_favorite(other, true).unwrap(); let listen = db.start_listen(other).unwrap(); db.add_listened(listen, 30_000).unwrap(); }
        both(&mut one, &mut two);
        let (playlists, favorites) = look(&a);
        let mut titles = playlists[0].1.clone(); titles.sort();
        assert_eq!((playlists.len(), titles, favorites), (2, ["Due", "Quattro", "Tre", "Uno"].map(str::to_owned).into(), vec!["Quattro".to_owned(), "Uno".into()]));
        for db in [&a, &b] { assert_eq!(db.lock().unwrap().totals(crate::stats::Period::All).unwrap().listened_ms, 120_000); }
        // Changes on both sides at once, a favourite removed, a playlist deleted
        { let db = a.lock().unwrap(); let id = db.playlists().unwrap()[0].id; let entries = db.entries(id).unwrap(); db.remove_entries(&[entries[0].id]).unwrap(); db.set_favorite(songs[0], false).unwrap(); }
        { let mut db = b.lock().unwrap(); let lists = db.playlists().unwrap(); db.edit_playlist(lists[0].id, "Estate", "nuova", None).unwrap(); db.delete_playlist(lists[1].id).unwrap(); let new = db.create_playlist("Prima", "", None).unwrap(); db.order_playlists(&[new, lists[0].id]).unwrap(); }
        both(&mut one, &mut two);
        let (playlists, favorites) = look(&b);
        assert_eq!((playlists.iter().map(|list| (list.0.as_str(), list.1.len())).collect::<Vec<_>>(), favorites), (vec![("Prima", 0), ("Estate", 3)], vec!["Quattro".to_owned()]));
        // Nothing left to send
        assert_eq!((a.lock().unwrap().new_docs("aaaa").unwrap().len(), b.lock().unwrap().new_docs("bbbb").unwrap().len()), (0, 0));

        // The recovery code gives a new password, keeps the data and signs the other PCs out
        let (three, _) = renew(&server, &name, &code.to_lowercase(), true, "nuova password").unwrap();
        assert_eq!(three.key, one.key);
        assert_eq!(two.pull(&server).err().unwrap().downcast::<Refused>().unwrap().code, "signed_out");
        assert_eq!(refused(login(&server, &name, "una password")), "wrong");
        assert!(renew(&server, &name, &code, true, "altra").is_err());
        assert_eq!(three.pull(&server).unwrap().0.iter().filter(|doc| doc.content.is_some()).count(), 7);
        erase(&server, &name, "nuova password").unwrap();
        assert!(three.pull(&server).is_err());
    }
    #[test]
    fn windows_keeps_the_account() { let locked = protect(b"secret", false).unwrap(); assert_ne!(locked, b"secret"); assert_eq!(protect(&locked, true).unwrap(), b"secret"); }
}

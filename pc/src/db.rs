//! library.db, the same file as Sonus 1.x. Changes are only additions, so 1.x can still open it.
use crate::config::Paths;
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const STREAM_PREFIX: &str = "stream:";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS songs (
    id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL, title TEXT, artist TEXT, album TEXT,
    duration REAL DEFAULT 0, cover TEXT, source TEXT DEFAULT 'local', url TEXT, addedAt REAL,
    playCount INTEGER DEFAULT 0, lastPlayed REAL, favorite INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, description TEXT DEFAULT '', cover TEXT,
    createdAt REAL, position INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS playlistSongs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlistId INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    songId INTEGER NOT NULL REFERENCES songs(id) ON DELETE CASCADE, position INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS loops (
    id INTEGER PRIMARY KEY AUTOINCREMENT, songId INTEGER NOT NULL REFERENCES songs(id) ON DELETE CASCADE,
    name TEXT, startMs INTEGER NOT NULL, endMs INTEGER NOT NULL, createdAt REAL);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS sharedPlaylists (
    playlistId INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE, code TEXT NOT NULL, snapshot TEXT);
CREATE INDEX IF NOT EXISTS idxPlaylistSongs ON playlistSongs(playlistId, position);
CREATE INDEX IF NOT EXISTS idxLoops ON loops(songId);
-- 2.0: one row per listen. Title and artist are copied so the stats survive a deleted song.
CREATE TABLE IF NOT EXISTS listens (
    id INTEGER PRIMARY KEY AUTOINCREMENT, songId INTEGER REFERENCES songs(id) ON DELETE SET NULL,
    title TEXT NOT NULL, artist TEXT NOT NULL, startedAt REAL NOT NULL, listenedMs INTEGER NOT NULL DEFAULT 0,
    plays INTEGER NOT NULL DEFAULT 1, estimated INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS idxListensTime ON listens(startedAt);
CREATE INDEX IF NOT EXISTS idxListensSong ON listens(songId);
-- What the account server has: content is the last version both sides knew
CREATE TABLE IF NOT EXISTS syncDocs (id TEXT PRIMARY KEY, version INTEGER NOT NULL DEFAULT 0, content TEXT, playlistId INTEGER);
";

/// Temporary: counts the edits of this run.
const COUNTED: &str = "
CREATE TEMP TABLE edits (count INTEGER);
INSERT INTO edits VALUES (0);
CREATE TEMP TRIGGER editA AFTER INSERT ON playlists BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editB AFTER UPDATE ON playlists BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editC AFTER DELETE ON playlists BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editD AFTER INSERT ON playlistSongs BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editE AFTER UPDATE ON playlistSongs BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editF AFTER DELETE ON playlistSongs BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editG AFTER UPDATE OF favorite, title, artist, album, url ON songs BEGIN UPDATE edits SET count=count+1; END;
CREATE TEMP TRIGGER editH AFTER INSERT ON songs WHEN NEW.favorite=1 BEGIN UPDATE edits SET count=count+1; END;
";

const ADDED_COLUMNS: &[(&str, &str, &str)] = &[
    ("songs", "lyrics", "TEXT"), ("songs", "syncedLyrics", "TEXT"), ("songs", "lyricsChecked", "INTEGER DEFAULT 0"),
    ("songs", "lyricsAuto", "INTEGER DEFAULT 1"), ("songs", "videoPath", "TEXT"), ("songs", "videoUrl", "TEXT"),
    ("songs", "videoAuto", "INTEGER DEFAULT 1"), ("songs", "videoChecked", "INTEGER DEFAULT 0"), ("songs", "cutInfo", "TEXT"),
    ("songs", "songRate", "REAL DEFAULT 1.0"), ("songs", "keepPitch", "INTEGER DEFAULT 1"),
    ("songs", "reverbWet", "REAL DEFAULT 0"), ("songs", "reverbSize", "REAL DEFAULT 1.8"),
    ("songs", "hidden", "INTEGER DEFAULT 0"), ("songs", "bassBoost", "REAL DEFAULT 0"),
    ("playlistSongs", "shareKey", "TEXT"), ("listens", "device", "TEXT"),
];

const SONG: &str = "s.id, s.path, s.title, s.artist, s.album, s.duration, s.cover, s.source, s.url, s.addedAt, \
    s.playCount, s.lastPlayed, s.favorite, s.hidden, s.videoPath, s.videoUrl";

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_secs_f64()).unwrap_or(0.0)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub id: i64, pub path: String, pub title: String, pub artist: String, pub album: String, pub duration: f64,
    pub cover: Option<String>, pub source: String, pub url: Option<String>, pub added_at: f64,
    pub play_count: i64, pub last_played: Option<f64>, pub favorite: bool, pub hidden: bool,
    pub video_path: Option<String>, pub video_url: Option<String>,
}

impl Song {
    pub fn stream_target(&self) -> Option<&str> { self.path.strip_prefix(STREAM_PREFIX) }
    fn read(row: &Row) -> rusqlite::Result<Self> {
        let text = |index| row.get::<_, Option<String>>(index).map(Option::unwrap_or_default);
        Ok(Self {
            id: row.get(0)?, path: row.get(1)?, title: text(2)?, artist: text(3)?, album: text(4)?,
            duration: row.get::<_, Option<f64>>(5)?.unwrap_or(0.0), cover: row.get(6)?, source: text(7)?, url: row.get(8)?,
            added_at: row.get::<_, Option<f64>>(9)?.unwrap_or(0.0), play_count: row.get::<_, Option<i64>>(10)?.unwrap_or(0),
            last_played: row.get(11)?, favorite: row.get::<_, Option<i64>>(12)?.unwrap_or(0) != 0,
            hidden: row.get::<_, Option<i64>>(13)?.unwrap_or(0) != 0, video_path: row.get(14)?, video_url: row.get(15)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    pub id: i64, pub name: String, pub description: String, pub cover: Option<String>, pub song_count: i64, pub shared: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry { pub id: i64, pub share_key: Option<String>, pub song: Song }

#[derive(Clone, Debug, PartialEq)]
pub struct Loop { pub id: i64, pub name: String, pub start_ms: i64, pub end_ms: i64 }

pub struct NewSong<'a> {
    pub path: &'a str, pub title: &'a str, pub artist: &'a str, pub album: &'a str, pub duration: f64,
    pub cover: Option<&'a str>, pub source: &'a str, pub url: Option<&'a str>, pub hidden: bool,
}

pub struct Database { pub(crate) connection: Connection }

impl Database {
    /// Opens the library. The first time 2.0 meets a 1.x library it saves a full copy before touching anything.
    pub fn open(paths: &Paths) -> Result<Self> {
        let file = paths.database();
        let existed = file.exists();
        let mut connection = Connection::open(&file).context("library.db")?;
        connection.busy_timeout(Duration::from_secs(5))?;
        if existed && !Self::has_table(&connection, "listens")? {
            Self::back_up(&connection, paths).context("backup of the 1.x library")?;
        }
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        Self::migrate(&mut connection)?;
        connection.execute_batch(COUNTED)?;
        Ok(Self { connection })
    }

    fn has_table(connection: &Connection, name: &str) -> Result<bool> {
        Ok(connection.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?", [name], |row| row.get::<_, i64>(0))? > 0)
    }

    fn back_up(connection: &Connection, paths: &Paths) -> Result<()> {
        let folder = paths.backup();
        std::fs::create_dir_all(&folder)?;
        let target = folder.join("library.db");
        if !target.exists() {
            let partial = folder.join("library.db.part");
            let _ = std::fs::remove_file(&partial);
            {
                let mut copy = Connection::open(&partial)?;
                // SQLite's own backup also includes what is still in the -wal file
                rusqlite::backup::Backup::new(connection, &mut copy)?.run_to_completion(1000, Duration::ZERO, None)?;
            }
            std::fs::rename(partial, target)?;
        }
        let settings = folder.join("settings.json");
        if paths.settings().exists() && !settings.exists() { std::fs::copy(paths.settings(), settings)?; }
        Ok(())
    }

    fn migrate(connection: &mut Connection) -> Result<()> {
        let transaction = connection.transaction()?;
        let first_time = !Self::has_table(&transaction, "listens")?;
        transaction.execute_batch(SCHEMA)?;
        for (table, column, kind) in ADDED_COLUMNS {
            let exists: i64 = transaction.query_row("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name=?", [table, column], |row| row.get(0))?;
            if exists == 0 { transaction.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"), [])?; }
        }
        if first_time {
            // 1.x only counted plays: the minutes before 2.0 are an estimate and are marked as such
            transaction.execute(
                "INSERT INTO listens (songId, title, artist, startedAt, listenedMs, plays, estimated)
                 SELECT id, COALESCE(title,''), COALESCE(artist,''), COALESCE(lastPlayed, addedAt, 0),
                        CAST(COALESCE(duration,0) * 1000 * playCount AS INTEGER), playCount, 1
                 FROM songs WHERE playCount > 0", [])?;
        }
        transaction.execute("INSERT OR IGNORE INTO meta VALUES ('schemaVersion', '2')", [])?;
        transaction.commit()?;
        Ok(())
    }

    fn songs(&self, tail: &str, values: impl rusqlite::Params) -> Result<Vec<Song>> {
        let mut statement = self.connection.prepare_cached(&format!("SELECT {SONG} FROM songs s {tail}"))?;
        Ok(statement.query_map(values, Song::read)?.collect::<rusqlite::Result<_>>()?)
    }
    pub fn all_songs(&self) -> Result<Vec<Song>> { self.songs("WHERE s.hidden=0 ORDER BY s.addedAt DESC", []) }
    pub fn favorites(&self) -> Result<Vec<Song>> { self.songs("WHERE s.favorite=1 AND s.hidden=0 ORDER BY s.title COLLATE NOCASE", []) }
    pub fn recently_played(&self, limit: i64) -> Result<Vec<Song>> {
        self.songs("WHERE s.lastPlayed IS NOT NULL ORDER BY s.lastPlayed DESC LIMIT ?", [limit])
    }
    pub fn song(&self, id: i64) -> Result<Option<Song>> { Ok(self.songs("WHERE s.id=?", [id])?.pop()) }
    pub fn song_by_path(&self, path: &str) -> Result<Option<Song>> { Ok(self.songs("WHERE s.path=?", [path])?.pop()) }
    pub fn song_by_url(&self, url: &str) -> Result<Option<Song>> {
        Ok(self.songs("WHERE s.url=? ORDER BY (s.path LIKE 'stream:%'), s.hidden LIMIT 1", [url])?.pop())
    }
    pub fn search(&self, text: &str) -> Result<Vec<Song>> {
        let escaped = text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        self.songs("WHERE s.hidden=0 AND (s.title LIKE ?1 ESCAPE '\\' OR s.artist LIKE ?1 ESCAPE '\\' OR s.album LIKE ?1 ESCAPE '\\') \
                    ORDER BY s.title COLLATE NOCASE", [format!("%{escaped}%")])
    }
    /// Keeps the order (and repetitions) of `ids`, skipping songs that no longer exist.
    pub fn songs_by_ids(&self, ids: &[i64]) -> Result<Vec<Song>> {
        let mut result = Vec::with_capacity(ids.len());
        for id in ids { result.extend(self.song(*id)?); }
        Ok(result)
    }

    /// Returns the existing row if the path is already known; asking for a visible song un-hides it.
    pub fn add_song(&self, song: &NewSong) -> Result<i64> {
        let known: Option<i64> = self.connection.query_row("SELECT id FROM songs WHERE path=?", [song.path], |row| row.get(0)).optional()?;
        if let Some(id) = known {
            if !song.hidden { self.connection.execute("UPDATE songs SET hidden=0 WHERE id=?", [id])?; }
            return Ok(id);
        }
        self.connection.execute(
            "INSERT INTO songs (path, title, artist, album, duration, cover, source, url, addedAt, hidden) VALUES (?,?,?,?,?,?,?,?,?,?)",
            params![song.path, song.title, song.artist, song.album, song.duration, song.cover, song.source, song.url, now(), song.hidden])?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        self.connection.execute("UPDATE songs SET favorite=?1, hidden=CASE WHEN ?1 THEN 0 ELSE hidden END WHERE id=?2", params![favorite, id])?;
        Ok(())
    }
    pub fn edit_song(&self, id: i64, title: &str, artist: &str, album: &str, cover: Option<&str>) -> Result<()> {
        self.connection.execute("UPDATE songs SET title=?, artist=?, album=?, cover=? WHERE id=?", params![title, artist, album, cover, id])?;
        Ok(())
    }
    pub fn delete_songs(&mut self, ids: &[i64]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for id in ids { transaction.execute("DELETE FROM songs WHERE id=?", [id])?; }
        Ok(transaction.commit()?)
    }

    /// Moves the listens of an invented library over the past months.
    #[doc(hidden)]
    pub fn spread_for_tests(&self) { self.connection.execute("UPDATE listens SET startedAt=startedAt - ((id*7919) % 97) * ((id*31) % 4) * 43200.0", []).unwrap(); }
    /// (lyrics, looked for already, look for them automatically, cut information)
    pub fn lyrics(&self, id: i64) -> Result<(crate::lyrics::Lyrics, bool, bool, serde_json::Value)> {
        Ok(self.connection.query_row("SELECT COALESCE(lyrics,''), COALESCE(syncedLyrics,''), COALESCE(lyricsChecked,0), COALESCE(lyricsAuto,1), cutInfo FROM songs WHERE id=?", [id],
            |row| Ok((crate::lyrics::Lyrics { plain: row.get(0)?, synced: row.get(1)? }, row.get::<_, i64>(2)? != 0, row.get::<_, i64>(3)? != 0, row.get::<_, Option<String>>(4)?.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default())))?)
    }
    pub fn set_lyrics(&self, id: i64, lyrics: &crate::lyrics::Lyrics) -> Result<()> { self.connection.execute("UPDATE songs SET lyrics=?, syncedLyrics=?, lyricsChecked=1 WHERE id=?", params![lyrics.plain, lyrics.synced, id])?; Ok(()) }
    pub fn set_lyrics_auto(&self, id: i64, on: bool) -> Result<()> { self.connection.execute("UPDATE songs SET lyricsAuto=?1, lyricsChecked=CASE WHEN ?1 AND COALESCE(lyrics,'')='' THEN 0 ELSE lyricsChecked END WHERE id=?2", params![on, id])?; Ok(()) }
    /// Songs whose lyrics were not found get another chance when the search becomes better.
    pub fn forget_missing_lyrics(&self) -> Result<()> { self.connection.execute("UPDATE songs SET lyricsChecked=0 WHERE COALESCE(lyrics,'')='' AND COALESCE(syncedLyrics,'')=''", [])?; Ok(()) }
    /// Artist, title and address of every song, to know what is already there.
    pub fn known_songs(&self) -> Result<Vec<Song>> { self.songs("", []) }
    pub fn set_cover(&self, id: i64, cover: &str) -> Result<()> { self.connection.execute("UPDATE songs SET cover=? WHERE id=?", params![cover, id])?; Ok(()) }
    pub fn find_song(&self, title: &str, artist: &str) -> Result<Option<Song>> {
        Ok(self.songs("WHERE lower(s.title)=lower(?1) AND (?2='' OR lower(s.artist) LIKE lower(?3)) ORDER BY (s.path LIKE 'stream:%'), s.hidden LIMIT 1", [title.trim(), artist.trim(), &format!("%{}%", artist.trim())])?.pop())
    }
    /// Goes up with every change of playlists, favourites and song names (not while listening).
    pub fn changes(&self) -> i64 { self.connection.query_row("SELECT count FROM edits", [], |row| row.get(0)).unwrap_or(0) }
    /// (playlist, code, last version everybody had)
    pub fn shared_playlists(&self) -> Result<Vec<(i64, String, Option<serde_json::Value>)>> {
        let mut statement = self.connection.prepare_cached("SELECT h.playlistId, h.code, h.snapshot FROM sharedPlaylists h JOIN playlists p ON p.id=h.playlistId")?;
        Ok(statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<String>>(2)?.and_then(|text| serde_json::from_str(&text).ok()))))?.collect::<rusqlite::Result<_>>()?)
    }
    pub fn set_shared(&self, playlist: i64, code: &str, version: &serde_json::Value) -> Result<()> { self.connection.execute("INSERT OR REPLACE INTO sharedPlaylists (playlistId, code, snapshot) VALUES (?,?,?)", params![playlist, code, version.to_string()])?; Ok(()) }
    pub fn unshare(&self, playlist: i64) -> Result<()> { self.connection.execute("DELETE FROM sharedPlaylists WHERE playlistId=?", [playlist])?; Ok(()) }
    pub fn set_share_key(&self, entry: i64, key: &str) -> Result<()> { self.connection.execute("UPDATE playlistSongs SET shareKey=? WHERE id=?", params![key, entry])?; Ok(()) }
    pub fn add_entry(&self, playlist: i64, song: i64, key: &str) -> Result<i64> {
        self.connection.execute("INSERT INTO playlistSongs (playlistId, songId, position, shareKey) VALUES (?1, ?2, (SELECT COALESCE(MAX(position),-1)+1 FROM playlistSongs WHERE playlistId=?1), ?3)", params![playlist, song, key])?;
        Ok(self.connection.last_insert_rowid())
    }
    /// What was cut from a song, and its words when they are already known.
    pub fn set_cut(&self, id: i64, info: &serde_json::Value, lyrics: Option<&crate::lyrics::Lyrics>) -> Result<()> {
        self.connection.execute("UPDATE songs SET cutInfo=?, lyrics=?, syncedLyrics=?, lyricsChecked=? WHERE id=?", params![info.to_string(), lyrics.map(|lyrics| &lyrics.plain), lyrics.map(|lyrics| &lyrics.synced), lyrics.is_some(), id])?;
        Ok(())
    }
    /// The song now is another file; loops that begin after its end disappear.
    pub fn replace_file(&self, id: i64, path: &str, duration: f64) -> Result<()> {
        self.connection.execute("UPDATE songs SET path=?, duration=?, hidden=0 WHERE id=?", params![path, duration, id])?;
        self.connection.execute("DELETE FROM loops WHERE songId=? AND startMs>=?", params![id, (duration * 1000.0) as i64])?;
        Ok(())
    }
    pub fn set_path(&self, id: i64, path: &str, url: Option<&str>) -> Result<()> { self.connection.execute("UPDATE songs SET path=?, url=COALESCE(?, url) WHERE id=?", params![path, url, id])?; Ok(()) }
    pub fn video_auto(&self, id: i64) -> Result<bool> { Ok(self.connection.query_row("SELECT COALESCE(videoAuto,1) FROM songs WHERE id=?", [id], |row| row.get::<_, i64>(0))? != 0) }
    pub fn set_video_auto(&self, id: i64, on: bool) -> Result<()> { self.connection.execute("UPDATE songs SET videoAuto=? WHERE id=?", params![on, id])?; Ok(()) }
    pub fn local_hour(&self) -> i64 { self.connection.query_row("SELECT CAST(strftime('%H','now','localtime') AS INTEGER)", [], |row| row.get(0)).unwrap_or(12) }
    pub fn set_duration(&self, id: i64, seconds: f64) -> Result<()> { self.connection.execute("UPDATE songs SET duration=? WHERE id=?", params![seconds, id])?; Ok(()) }
    pub fn unhide(&self, ids: &[i64]) -> Result<()> { for id in ids { self.connection.execute("UPDATE songs SET hidden=0 WHERE id=?", [id])?; } Ok(()) }
    /// The audio of a song moved: downloaded to a file, or back to streaming only.
    pub fn set_audio(&self, id: i64, path: &str, source: &str, url: Option<&str>, duration: f64) -> Result<()> {
        self.connection.execute("UPDATE songs SET path=?1, source=?2, url=COALESCE(?3, url), duration=CASE WHEN ?4>0 THEN ?4 ELSE duration END, hidden=0 WHERE id=?5", params![path, source, url, duration, id])?;
        Ok(())
    }
    pub fn set_video(&self, id: i64, path: Option<&str>, url: Option<&str>) -> Result<()> { self.connection.execute("UPDATE songs SET videoPath=?, videoUrl=?, videoChecked=1 WHERE id=?", params![path, url, id])?; Ok(()) }
    /// Playlists, loops and listened minutes of a duplicate go to the song that stays.
    pub fn merge_song(&mut self, duplicate: i64, kept: i64) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for table in ["playlistSongs", "loops", "listens"] { transaction.execute(&format!("UPDATE {table} SET songId=? WHERE songId=?"), [kept, duplicate])?; }
        transaction.execute("DELETE FROM songs WHERE id=?", [duplicate])?;
        Ok(transaction.commit()?)
    }
    pub fn by_artist(&self, artist: &str) -> Result<Vec<Song>> { self.songs("WHERE s.hidden=0 AND lower(s.artist)=lower(?) ORDER BY s.title COLLATE NOCASE", [artist]) }
    pub fn recently_added(&self, limit: i64) -> Result<Vec<Song>> { self.songs("WHERE s.hidden=0 ORDER BY s.addedAt DESC LIMIT ?", [limit]) }
    pub fn never_heard(&self) -> Result<Vec<Song>> { self.songs("WHERE s.hidden=0 AND s.lastPlayed IS NULL ORDER BY s.addedAt DESC", []) }
    /// Songs heard often, but not in the last two months
    pub fn forgotten(&self) -> Result<Vec<Song>> { self.songs("WHERE s.hidden=0 AND s.playCount>=3 AND s.lastPlayed<? ORDER BY s.playCount DESC LIMIT 100", [now() - 60.0 * 86400.0]) }
    pub fn most_heard(&self, limit: i64) -> Result<Vec<Song>> { self.songs("JOIN (SELECT songId, SUM(listenedMs) AS heard FROM listens WHERE songId IS NOT NULL GROUP BY songId) l ON l.songId=s.id WHERE s.hidden=0 ORDER BY l.heard DESC LIMIT ?", [limit]) }

    // ---------- playlists ----------
    /// (first cover, total seconds) of every playlist
    pub fn playlist_looks(&self) -> Result<std::collections::HashMap<i64, (Option<String>, f64)>> {
        let mut statement = self.connection.prepare_cached("SELECT e.playlistId, s.cover, COALESCE(s.duration,0) FROM playlistSongs e JOIN songs s ON s.id=e.songId ORDER BY e.playlistId, e.position, e.id")?;
        let mut looks = std::collections::HashMap::new();
        for row in statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, f64>(2)?)))? {
            let (playlist, cover, seconds) = row?;
            let look: &mut (Option<String>, f64) = looks.entry(playlist).or_default();
            if look.0.is_none() { look.0 = cover; }
            look.1 += seconds;
        }
        Ok(looks)
    }
    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT p.id, p.name, COALESCE(p.description,''), p.cover, (SELECT COUNT(*) FROM playlistSongs e WHERE e.playlistId=p.id),
                    EXISTS(SELECT 1 FROM sharedPlaylists h WHERE h.playlistId=p.id) FROM playlists p ORDER BY p.position, p.id")?;
        Ok(statement.query_map([], |row| Ok(Playlist {
            id: row.get(0)?, name: row.get(1)?, description: row.get(2)?, cover: row.get(3)?, song_count: row.get(4)?, shared: row.get(5)?,
        }))?.collect::<rusqlite::Result<_>>()?)
    }
    pub fn create_playlist(&self, name: &str, description: &str, cover: Option<&str>) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO playlists (name, description, cover, createdAt, position)
             VALUES (?,?,?,?,(SELECT COALESCE(MAX(position),-1)+1 FROM playlists))", params![name, description, cover, now()])?;
        Ok(self.connection.last_insert_rowid())
    }
    pub fn edit_playlist(&self, id: i64, name: &str, description: &str, cover: Option<&str>) -> Result<()> {
        self.connection.execute("UPDATE playlists SET name=?, description=?, cover=? WHERE id=?", params![name, description, cover, id])?;
        Ok(())
    }
    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        self.connection.execute("DELETE FROM playlists WHERE id=?", [id])?;
        Ok(())
    }
    pub fn entries(&self, playlist: i64) -> Result<Vec<Entry>> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {SONG}, e.id, e.shareKey FROM playlistSongs e JOIN songs s ON s.id=e.songId WHERE e.playlistId=? ORDER BY e.position, e.id"))?;
        Ok(statement.query_map([playlist], |row| Ok(Entry { song: Song::read(row)?, id: row.get(16)?, share_key: row.get(17)? }))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn add_to_playlist(&mut self, playlist: i64, songs: &[i64]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for song in songs {
            transaction.execute(
                "INSERT INTO playlistSongs (playlistId, songId, position)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(position),-1)+1 FROM playlistSongs WHERE playlistId=?1))", [playlist, *song])?;
        }
        Ok(transaction.commit()?)
    }
    pub fn remove_entries(&self, entries: &[i64]) -> Result<()> {
        if entries.is_empty() { return Ok(()); }
        let marks = vec!["?"; entries.len()].join(",");
        self.connection.execute(&format!("DELETE FROM playlistSongs WHERE id IN ({marks})"), params_from_iter(entries.iter().map(|id| Value::from(*id))))?;
        Ok(())
    }
    pub fn order_entries(&mut self, entries: &[i64]) -> Result<()> { self.reorder("playlistSongs", entries) }
    pub fn order_playlists(&mut self, playlists: &[i64]) -> Result<()> { self.reorder("playlists", playlists) }
    fn reorder(&mut self, table: &str, ids: &[i64]) -> Result<()> {
        let transaction = self.connection.savepoint()?;
        for (position, id) in ids.iter().enumerate() {
            transaction.execute(&format!("UPDATE {table} SET position=? WHERE id=?"), params![position as i64, id])?;
        }
        Ok(transaction.commit()?)
    }

    // ---------- loops ----------
    pub fn loops(&self, song: i64) -> Result<Vec<Loop>> {
        let mut statement = self.connection.prepare_cached("SELECT id, COALESCE(name,''), startMs, endMs FROM loops WHERE songId=? ORDER BY startMs")?;
        Ok(statement.query_map([song], |row| Ok(Loop { id: row.get(0)?, name: row.get(1)?, start_ms: row.get(2)?, end_ms: row.get(3)? }))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn add_loop(&self, song: i64, name: &str, start_ms: i64, end_ms: i64) -> Result<i64> {
        self.connection.execute("INSERT INTO loops (songId, name, startMs, endMs, createdAt) VALUES (?,?,?,?,?)", params![song, name, start_ms, end_ms, now()])?;
        Ok(self.connection.last_insert_rowid())
    }
    pub fn edit_loop(&self, id: i64, name: &str, start_ms: i64, end_ms: i64) -> Result<()> {
        self.connection.execute("UPDATE loops SET name=?, startMs=?, endMs=? WHERE id=?", params![name, start_ms, end_ms, id])?;
        Ok(())
    }
    pub fn delete_loop(&self, id: i64) -> Result<()> {
        self.connection.execute("DELETE FROM loops WHERE id=?", [id])?;
        Ok(())
    }
}

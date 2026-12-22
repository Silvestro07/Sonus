//! Listening statistics. Only audio really heard counts: the player reports progress, not song length.
use crate::db::{Database, now};
use anyhow::Result;
use rusqlite::params;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Period { Week, Month, Year, All }

impl Period {
    fn since(self) -> f64 {
        let days = match self { Self::Week => 7.0, Self::Month => 30.0, Self::Year => 365.0, Self::All => return f64::MIN };
        now() - days * 86400.0
    }
    /// Estimated 1.x minutes have no real dates, so they only belong to "all time"
    fn estimates(self) -> bool { self == Self::All }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ranked { pub song_id: Option<i64>, pub name: String, pub artist: String, pub listened_ms: i64, pub plays: i64, pub estimated: bool }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals { pub listened_ms: i64, pub plays: i64, pub songs: i64, pub artists: i64, pub estimated_ms: i64 }

impl Database {
    /// Called when a song starts; the returned id is then used with `add_listened`.
    pub fn start_listen(&mut self, song: i64) -> Result<i64> {
        let transaction = self.connection.transaction()?;
        let time = now();
        transaction.execute("UPDATE songs SET playCount=playCount+1, lastPlayed=? WHERE id=?", params![time, song])?;
        transaction.execute("INSERT INTO listens (songId, title, artist, startedAt) SELECT id, COALESCE(title,''), COALESCE(artist,''), ? FROM songs WHERE id=?",
            params![time, song])?;
        let id = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(id)
    }
    pub fn add_listened(&self, listen: i64, milliseconds: i64) -> Result<()> {
        self.connection.execute("UPDATE listens SET listenedMs=listenedMs+? WHERE id=?", [milliseconds.max(0), listen])?;
        Ok(())
    }
    /// (listened ms, contains an estimate) shown next to every song.
    pub fn song_listened(&self, song: i64) -> Result<(i64, bool)> {
        Ok(self.connection.query_row("SELECT COALESCE(SUM(listenedMs),0), COALESCE(MAX(estimated),0) FROM listens WHERE songId=?", [song],
            |row| Ok((row.get(0)?, row.get(1)?)))?)
    }
    pub fn totals(&self, period: Period) -> Result<Totals> {
        Ok(self.connection.query_row(
            "SELECT COALESCE(SUM(listenedMs),0), COALESCE(SUM(plays),0), COUNT(DISTINCT lower(title)||char(0)||lower(artist)),
                    COUNT(DISTINCT NULLIF(lower(artist),'')), COALESCE(SUM(CASE WHEN estimated THEN listenedMs END),0)
             FROM listens WHERE startedAt>=? AND (estimated=0 OR ?)", params![period.since(), period.estimates()],
            |row| Ok(Totals { listened_ms: row.get(0)?, plays: row.get(1)?, songs: row.get(2)?, artists: row.get(3)?, estimated_ms: row.get(4)? }))?)
    }
    pub fn top_songs(&self, period: Period, limit: i64) -> Result<Vec<Ranked>> {
        self.ranked("MAX(songId), title, artist", "lower(title), lower(artist)", "1", period, limit)
    }
    pub fn top_artists(&self, period: Period, limit: i64) -> Result<Vec<Ranked>> {
        self.ranked("NULL, artist, artist", "lower(artist)", "artist<>''", period, limit)
    }
    fn ranked(&self, fields: &str, group: &str, filter: &str, period: Period, limit: i64) -> Result<Vec<Ranked>> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {fields}, SUM(listenedMs) AS heard, SUM(plays) AS played, MAX(estimated) FROM listens
             WHERE startedAt>=? AND (estimated=0 OR ?) AND {filter} GROUP BY {group} ORDER BY heard DESC, played DESC LIMIT ?"))?;
        Ok(statement.query_map(params![period.since(), period.estimates(), limit], |row| Ok(Ranked {
            song_id: row.get(0)?, name: row.get(1)?, artist: row.get(2)?, listened_ms: row.get(3)?, plays: row.get(4)?, estimated: row.get(5)?,
        }))?.collect::<rusqlite::Result<_>>()?)
    }
    /// When the first real (not estimated) listen happened
    pub fn first_listen(&self) -> Result<Option<f64>> { Ok(self.connection.query_row("SELECT MIN(startedAt) FROM listens WHERE estimated=0", [], |row| row.get(0))?) }
    pub fn all_listened(&self) -> Result<std::collections::HashMap<i64, i64>> {
        let mut statement = self.connection.prepare_cached("SELECT songId, SUM(listenedMs) FROM listens WHERE songId IS NOT NULL GROUP BY songId")?;
        Ok(statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    }
    /// The activity chart, oldest first: the last `count` days, or months. (year, month, day, weekday from Sunday, ms)
    pub fn activity(&self, months: bool, count: i64) -> Result<Vec<Activity>> {
        let (format, step) = if months { ("%Y-%m", "months") } else { ("%Y-%m-%d", "days") };
        let start = if months { "start of month" } else { "start of day" };
        let mut statement = self.connection.prepare_cached(&format!(
            "WITH RECURSIVE slots(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM slots WHERE n<?1-1),
             heard(slot, ms) AS (SELECT strftime('{format}', startedAt, 'unixepoch', 'localtime'), SUM(listenedMs) FROM listens WHERE estimated=0 AND startedAt>=?2 GROUP BY 1)
             SELECT CAST(strftime('%m', day) AS INTEGER), CAST(strftime('%d', day) AS INTEGER), CAST(strftime('%w', day) AS INTEGER), COALESCE(ms,0)
             FROM (SELECT n, date('now', 'localtime', '{start}', '-'||n||' {step}') AS day FROM slots) LEFT JOIN heard ON slot=strftime('{format}', day) ORDER BY n DESC"))?;
        let since = now() - (count + 1) as f64 * if months { 31.0 } else { 1.0 } * 86400.0;
        Ok(statement.query_map(params![count, since], |row| Ok(Activity { month: row.get(0)?, day: row.get(1)?, weekday: row.get(2)?, listened_ms: row.get(3)? }))?.collect::<rusqlite::Result<_>>()?)
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Activity { pub month: i64, pub day: i64, pub weekday: i64, pub listened_ms: i64 }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Paths, db::NewSong};
    use rusqlite::Connection;

    fn add(database: &Database, path: &str, title: &str, artist: &str) -> i64 {
        database.add_song(&NewSong { path, title, artist, album: "", duration: 200.0, cover: None, source: "stream", url: None, hidden: false }).unwrap()
    }

    #[test]
    fn upgrades_a_1x_library_with_backup_and_estimates() {
        let folder = tempfile::tempdir().unwrap();
        let paths = Paths { data: folder.path().to_owned() };
        paths.create().unwrap();
        std::fs::write(paths.settings(), "{}").unwrap();
        // The oldest 1.x layout: none of the later columns
        let old = Connection::open(paths.database()).unwrap();
        old.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE songs (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL, title TEXT, artist TEXT, album TEXT, duration REAL DEFAULT 0,
              cover TEXT, source TEXT DEFAULT 'local', url TEXT, addedAt REAL, playCount INTEGER DEFAULT 0, lastPlayed REAL, favorite INTEGER DEFAULT 0);
            INSERT INTO songs (path, title, artist, duration, playCount, lastPlayed, favorite) VALUES ('stream:a', 'A', 'X', 100, 3, 1000, 1);").unwrap();
        // `old` stays open: its data is still only in the -wal file
        let database = Database::open(&paths).unwrap();
        assert_eq!(database.favorites().unwrap().len(), 1);
        assert_eq!(database.song_listened(1).unwrap(), (300_000, true));
        assert_eq!(database.totals(Period::Week).unwrap().listened_ms, 0);
        assert_eq!(database.totals(Period::All).unwrap().estimated_ms, 300_000);
        let copy = Connection::open(paths.backup().join("library.db")).unwrap();
        assert_eq!(copy.query_row("SELECT title FROM songs", [], |row| row.get::<_, String>(0)).unwrap(), "A");
        assert!(paths.backup().join("settings.json").exists());
        drop(database);
        // Opening again must not add the estimate twice
        assert_eq!(Database::open(&paths).unwrap().totals(Period::All).unwrap().listened_ms, 300_000);
    }

    #[test]
    fn ranks_songs_and_artists_and_survives_deletion() {
        let folder = tempfile::tempdir().unwrap();
        let paths = Paths { data: folder.path().to_owned() };
        let mut database = Database::open(&paths).unwrap();
        let (first, second) = (add(&database, "a", "One", "Artist"), add(&database, "b", "Two", "artist"));
        let listen = database.start_listen(first).unwrap();
        database.add_listened(listen, 60_000).unwrap();
        let listen = database.start_listen(second).unwrap();
        database.add_listened(listen, 90_000).unwrap();
        assert_eq!(database.top_songs(Period::Week, 10).unwrap()[0].name, "Two");
        let artists = database.top_artists(Period::All, 10).unwrap();
        assert_eq!((artists.len(), artists[0].listened_ms), (1, 150_000));
        assert_eq!(database.activity(false, 7).unwrap()[6].listened_ms, 150_000);
        database.delete_songs(&[second]).unwrap();
        assert_eq!(database.totals(Period::All).unwrap().listened_ms, 150_000);
    }

    #[test]
    fn playlists_keep_order_and_search_is_literal() {
        let folder = tempfile::tempdir().unwrap();
        let mut database = Database::open(&Paths { data: folder.path().to_owned() }).unwrap();
        let (first, second) = (add(&database, "a", "100%", "X"), add(&database, "b", "1000", "Y"));
        let playlist = database.create_playlist("Mix", "", None).unwrap();
        database.add_to_playlist(playlist, &[first, second, first]).unwrap();
        let mut entries: Vec<i64> = database.entries(playlist).unwrap().iter().map(|entry| entry.id).collect();
        entries.reverse();
        database.order_entries(&entries).unwrap();
        assert_eq!(database.entries(playlist).unwrap().iter().map(|entry| entry.id).collect::<Vec<_>>(), entries);
        database.remove_entries(&entries[..1]).unwrap();
        assert_eq!(database.playlists().unwrap()[0].song_count, 2);
        assert_eq!(database.search("100%").unwrap().len(), 1);
    }
}

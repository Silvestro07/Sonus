//! First start on a PC that only had Synth Music or Ken Music: their library is copied, the original stays as it is.
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};

const MEDIA: [&str; 17] = ["mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "webm", "mp4", "mkv", "jpg", "jpeg", "png", "webp", "gif", "bmp"];
const REWRITTEN: [&str; 7] = ["library.db", "library.db-wal", "library.db-shm", "library.db-journal", "settings.json", "log.txt", "log.txt.old"];

/// Songs and pictures are linked when possible, so they take no more space; they are never edited in place.
fn copy(from: &Path, to: &Path, top: bool) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let (path, name) = { let entry = entry?; (entry.path(), entry.file_name()) };
        let text = name.to_string_lossy().to_lowercase();
        if top && (text == "temp" || REWRITTEN.contains(&text.as_str())) { continue; }
        let target = to.join(&name);
        if path.is_dir() { copy(&path, &target, false)?; continue; }
        let media = path.extension().is_some_and(|extension| MEDIA.contains(&extension.to_string_lossy().to_lowercase().as_str()));
        if !(media && std::fs::hard_link(&path, &target).is_ok()) { std::fs::copy(&path, &target)?; }
    }
    Ok(())
}
fn moved(value: Value, old: &str, new: &str) -> Value {
    match value {
        Value::String(text) if text.starts_with(old) => Value::String(format!("{new}{}", &text[old.len()..])),
        Value::Array(list) => list.into_iter().map(|item| moved(item, old, new)).collect(),
        Value::Object(map) => Value::Object(map.into_iter().map(|(key, item)| (key, moved(item, old, new))).collect()),
        other => other,
    }
}
/// Returns the folder that was brought over, if there was one and this one has no library yet.
pub fn import(new: &Path, candidates: &[PathBuf]) -> Result<Option<PathBuf>> {
    if new.join("library.db").exists() { return Ok(None); }
    let Some(old) = candidates.iter().find(|folder| folder.join("library.db").is_file()) else { return Ok(None) };
    copy(old, new, true)?;
    let (old_text, new_text) = (old.to_string_lossy().into_owned(), new.to_string_lossy().into_owned());
    if let Ok(text) = std::fs::read(old.join("settings.json")) && let Ok(settings) = serde_json::from_slice::<Value>(&text) { std::fs::write(new.join("settings.json"), serde_json::to_vec_pretty(&moved(settings, &old_text, &new_text))?)?; }
    // The database gets its real name last: a copy interrupted halfway starts again next time
    let partial = new.join("library.importing");
    let _ = std::fs::remove_file(&partial);
    Connection::open_with_flags(old.join("library.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?.backup("main", &partial, None::<fn(rusqlite::backup::Progress)>)?;
    {
        let database = Connection::open(&partial)?;
        for (table, column) in [("songs", "path"), ("songs", "cover"), ("songs", "videoPath"), ("playlists", "cover")] {
            let _ = database.execute(&format!("UPDATE {table} SET {column} = ?1 || substr({column}, ?2) WHERE substr({column}, 1, ?3) = ?4"), rusqlite::params![new_text, old_text.chars().count() as i64 + 1, old_text.chars().count() as i64, old_text]);
        }
    }
    std::fs::rename(partial, new.join("library.db"))?;
    Ok(Some(old.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brings_over_an_old_library() {
        let folder = tempfile::tempdir().unwrap();
        let (old, new) = (folder.path().join("SynthMusic"), folder.path().join("Sonus"));
        std::fs::create_dir_all(old.join("music")).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("music/a.mp3"), "suono").unwrap();
        let song = old.join("music/a.mp3").to_string_lossy().into_owned();
        std::fs::write(old.join("settings.json"), serde_json::json!({ "musicDir": old.join("music").to_string_lossy(), "volume": 40 }).to_string()).unwrap();
        { let database = Connection::open(old.join("library.db")).unwrap(); database.execute_batch("CREATE TABLE songs (path TEXT, cover TEXT, videoPath TEXT); CREATE TABLE playlists (cover TEXT);").unwrap(); database.execute("INSERT INTO songs VALUES (?, NULL, 'stream:x')", [&song]).unwrap(); }
        assert_eq!(import(&new, &[folder.path().join("nothing"), old.clone()]).unwrap(), Some(old.clone()));
        let path: String = Connection::open(new.join("library.db")).unwrap().query_row("SELECT path FROM songs", [], |row| row.get(0)).unwrap();
        assert_eq!((std::fs::read_to_string(&path).unwrap(), Path::new(&path).starts_with(&new)), ("suono".into(), true));
        assert!(std::fs::read_to_string(new.join("settings.json")).unwrap().contains("Sonus") && old.join("library.db").exists());
        assert_eq!(import(&new, &[old]).unwrap(), None);
    }
}

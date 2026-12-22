//! Data folder and settings.json, shared with Sonus 1.x: unknown keys are kept, so going back to 1.x stays possible.
use anyhow::Result;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// Where accounts live (see server/). Empty: no accounts.
pub const ACCOUNTS: &str = "";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct Paths {
    pub data: PathBuf,
}

impl Paths {
    /// `%APPDATA%\Sonus`, or `SONUS_DATA_DIR` for tests.
    pub fn detect() -> Self {
        let data = std::env::var_os("SONUS_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("APPDATA").unwrap_or_else(|| ".".into())).join("Sonus")
        });
        Self { data }
    }
    pub fn database(&self) -> PathBuf { self.data.join("library.db") }
    pub fn settings(&self) -> PathBuf { self.data.join("settings.json") }
    pub fn covers(&self) -> PathBuf { self.data.join("covers") }
    pub fn temp(&self) -> PathBuf { self.data.join("temp") }
    pub fn music(&self) -> PathBuf { self.data.join("music") }
    pub fn audio_cache(&self) -> PathBuf { self.data.join("audio_cache") }
    pub fn backup(&self) -> PathBuf { self.data.join("backup_1.x") }

    pub fn create(&self) -> Result<()> {
        for folder in [self.data.clone(), self.covers(), self.temp(), self.music(), self.audio_cache()] {
            std::fs::create_dir_all(folder)?;
        }
        Ok(())
    }
}

fn defaults() -> Map<String, Value> {
    let value = json!({
        "volume": 70, "muted": false, "repeatMode": 0, "shuffle": false, "playbackRate": 1.0,
        "musicDir": null, "audioQuality": "192", "copyImported": false,
        "lastSongId": null, "lastPosition": 0, "lastQueue": [], "searchResults": 25, "searchOrder": "views",
        "windowGeometry": null, "rightPanelVisible": false,
        "eqEnabled": false, "eqGains": null, "eqPreamp": 0.0, "eqBalance": 0, "eqPreset": "Piatto", "eqCustomPresets": {},
        "autoVideo": true, "autoLyrics": true, "videoQuality": "720", "nowPlayingMode": "lyrics",
        "ambientVideo": true, "ambientMode": null, "pauseVideoInBackground": true,
        "autoCheckUpdates": true, "skippedVersion": "",
        "streamOnly": true, "streamDefaultApplied": false, "streamVideo": true,
        "discordPresence": true, "discordClientId": "",
        "fxTransitions": true, "fxCoverColors": true, "songColorSource": "cover", "songColorCustom": "#1ED760",
        "fxVisualizer": true, "fxMicro": true, "fxSongFade": true, "themeColors": {},
        "roomDelayMs": 0, "roomPreciseSync": false, "effects": {}, "videoFps": 0,
        // new in 2.0
        "language": "it", "accent": "#9B87F5", "glow": "#4C6FFF", "base": "#07070D", "background": "glow", "backgroundLight": "low", "backgroundTwo": false, "profileName": "", "crossfadeMs": 0, "audioCacheMb": 2048, "recentRooms": []
    });
    match value { Value::Object(map) => map, _ => unreachable!() }
}

pub struct Settings {
    path: PathBuf,
    values: Map<String, Value>,
    defaults: Map<String, Value>,
    dirty: bool,
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        let read = std::fs::read_to_string(path).ok();
        let values = match read.as_deref().map(serde_json::from_str::<Value>) {
            Some(Ok(Value::Object(map))) => map,
            Some(_) => {
                // Damaged file: keep a copy instead of silently overwriting it
                let _ = std::fs::copy(path, path.with_extension("json.damaged"));
                Map::new()
            }
            None => Map::new(),
        };
        Self { path: path.to_owned(), values, defaults: defaults(), dirty: false }
    }
    pub fn get(&self, key: &str) -> &Value {
        self.values.get(key).or_else(|| self.defaults.get(key)).unwrap_or(&Value::Null)
    }
    pub fn bool(&self, key: &str) -> bool { self.get(key).as_bool().unwrap_or(false) }
    /// 1.x sometimes wrote whole numbers as floats
    pub fn int(&self, key: &str) -> i64 {
        let value = self.get(key);
        value.as_i64().or_else(|| value.as_f64().map(|number| number as i64)).unwrap_or(0)
    }
    pub fn float(&self, key: &str) -> f64 { self.get(key).as_f64().unwrap_or(0.0) }
    pub fn text(&self, key: &str) -> &str { self.get(key).as_str().unwrap_or("") }
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        let value = value.into();
        if self.values.get(key) != Some(&value) {
            self.values.insert(key.to_owned(), value);
            self.dirty = true;
        }
    }
    /// Writes only when something changed; the replace is atomic.
    pub fn save(&mut self) -> Result<()> {
        if !self.dirty { return Ok(()); }
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(&self.values)?)?;
        std::fs::rename(&temporary, &self.path)?;
        self.dirty = false;
        Ok(())
    }
}

/// The old file stays until the new one is complete.
pub fn write_whole(path: &Path, data: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, data)?;
    Ok(std::fs::rename(&temporary, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unknown_keys_and_reads_defaults() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings.json");
        std::fs::write(&path, r#"{"volume": 33.0, "fromTheFuture": [1, 2]}"#).unwrap();
        let mut settings = Settings::load(&path);
        assert_eq!(settings.int("volume"), 33);
        assert!(settings.bool("autoLyrics"));
        settings.set("muted", true);
        settings.save().unwrap();
        let again = Settings::load(&path);
        assert!(again.bool("muted"));
        assert_eq!(again.get("fromTheFuture"), &json!([1, 2]));
    }

    #[test]
    fn damaged_file_is_kept_aside() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings.json");
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(Settings::load(&path).int("volume"), 70);
        assert!(path.with_extension("json.damaged").exists());
    }
}

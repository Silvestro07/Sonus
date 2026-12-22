//! Words and numbers shown to the user. The Italian text is the key, lang/en holds the English one.
use std::{collections::HashMap, sync::{LazyLock, atomic::{AtomicBool, Ordering}}};

static ENGLISH: AtomicBool = AtomicBool::new(false);
static TABLE: LazyLock<HashMap<String, String>> = LazyLock::new(|| read_po(include_str!("../../lang/en/LC_MESSAGES/sonus.po")));

pub fn set_english(english: bool) {
    ENGLISH.store(english, Ordering::Relaxed);
    let _ = slint::select_bundled_translation(if english { "en" } else { "" });
}
/// "1,2 Mln visualizzazioni"
pub fn views(count: i64) -> String {
    let (size, unit) = match count { 1_000_000_000.. => (1e9, "{} Mrd"), 1_000_000.. => (1e6, "{} Mln"), 10_000.. => (1e3, "{} mila"), _ => (1.0, "{}") };
    let number = count as f64 / size;
    let number = if size > 1e3 && number < 100.0 { format!("{:.1}", (number * 10.0).floor() / 10.0) } else { format!("{}", number.floor()) };
    let number = number.trim_end_matches(".0").replace('.', if english() { "." } else { "," });
    let number = match unit { "{} Mrd" => trf("{} Mrd", &[&number]), "{} Mln" => trf("{} Mln", &[&number]), "{} mila" => trf("{} mila", &[&number]), _ => number };
    if count == 1 { tr("1 visualizzazione") } else { trf("{} visualizzazioni", &[&number]) }
}
pub fn english() -> bool { ENGLISH.load(Ordering::Relaxed) }
pub fn tr(text: &str) -> String { if english() { TABLE.get(text).cloned().unwrap_or_else(|| text.to_owned()) } else { text.to_owned() } }
/// "{}" is replaced by the values, in order.
pub fn trf(text: &str, values: &[&str]) -> String { values.iter().fold(tr(text), |text, value| text.replacen("{}", value, 1)) }

pub fn read_po(text: &str) -> HashMap<String, String> {
    let (mut table, mut key) = (HashMap::new(), String::new());
    let unquote = |line: &str| line.trim().strip_prefix('"').and_then(|line| line.strip_suffix('"')).unwrap_or_default().replace("\\n", "\n").replace("\\\"", "\"");
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("msgid ") { key = unquote(rest); }
        else if let Some(rest) = line.strip_prefix("msgstr ") { let value = unquote(rest); if !key.is_empty() && !value.is_empty() { table.insert(std::mem::take(&mut key), value); } }
    }
    table
}

pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as i64;
    if seconds >= 3600 { format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60) } else { format!("{}:{:02}", seconds / 60, seconds % 60) }
}
/// "2 h 16 min", "48 min", "0 min"
pub fn spoken(milliseconds: i64) -> String {
    let minutes = (milliseconds + 30_000) / 60_000;
    match (minutes / 60, minutes % 60) { (0, minutes) if minutes == 0 && milliseconds > 0 => "< 1 min".into(), (0, minutes) => format!("{minutes} min"), (hours, 0) => format!("{hours} h"), (hours, minutes) => format!("{hours} h {minutes} min") }
}
pub fn songs(count: usize) -> String { if count == 1 { tr("1 canzone") } else { trf("{} canzoni", &[&count.to_string()]) } }
/// "ora", "2 ore fa", "3 giorni fa"
pub fn ago(seconds: f64) -> String {
    let minutes = ((sonus::db::now() - seconds) / 60.0).max(0.0) as i64;
    let (one, many, count) = if minutes < 60 { ("1 minuto fa", "{} minuti fa", minutes) } else if minutes < 1440 { ("1 ora fa", "{} ore fa", minutes / 60) } else { ("ieri", "{} giorni fa", minutes / 1440) };
    match count { 0 => tr("adesso"), 1 => tr(one), count => trf(many, &[&count.to_string()]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_readable() {
        assert_eq!((clock(78.9), clock(3725.0), clock(-1.0)), ("1:18".into(), "1:02:05".into(), "0:00".into()));
        assert_eq!((spoken(0), spoken(9_000), spoken(48 * 60_000), spoken(136 * 60_000), spoken(7_200_000)), ("0 min".into(), "< 1 min".into(), "48 min".into(), "2 h 16 min".into(), "2 h".into()));
    }
    /// Every sentence of the interface and of the code must exist in English too.
    #[test]
    fn everything_is_translated() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut missing = Vec::new();
        for (folder, pattern) in [("ui", r#"@tr\("((?:[^"\\]|\\.)*)""#), ("src/app", r#"\btrf?\("((?:[^"\\]|\\.)*)""#)] {
            let pattern = regex::Regex::new(pattern).unwrap();
            for file in std::fs::read_dir(root.join(folder)).unwrap().flatten().filter(|file| file.path().is_file()) {
                for found in pattern.captures_iter(&std::fs::read_to_string(file.path()).unwrap()) {
                    let text = found[1].replace("\\\"", "\"");
                    if !TABLE.contains_key(&text) && !missing.contains(&text) { missing.push(text); }
                }
            }
        }
        // Sentences that reach the screen in other ways: menus, settings, messages
        let quoted = regex::Regex::new(r#"(?:^|[^br\w\\])"((?:[^"\\]|\\.)*)""#).unwrap();
        const NAMES: [&str; 19] = ["APPDATA", "SynthMusic", "KenMusic", "Sonus\\n{}", "Sonus {}\\n{}\\nplaying={} loading={}\\n----- log -----\\n{}", "Audio", "English", "Italiano", "Stream", "Tests", "Slint", "Sonus", "MB", "GB", "Appearance", "Nightcore", "Slowed + Reverb", "Vaporwave", "MainWindow"];
        for file in std::fs::read_dir(root.join("src/app")).unwrap().flatten() {
            for line in std::fs::read_to_string(file.path()).unwrap().split("#[cfg(test)]").next().unwrap().lines().filter(|line| !["log!(", "eprintln!", "#[", "//", "cannot"].iter().any(|skip| line.contains(skip))) {
                for found in quoted.captures_iter(line) {
                    let text = found[1].replace("\\\"", "\"");
                    let sentence = text.starts_with(|letter: char| letter.is_uppercase()) && text.chars().filter(|letter| letter.is_alphabetic()).count() > 1 && !text.contains("{e") && !text.contains(": {}") || text.contains(' ') && text.starts_with(char::is_uppercase);
                    if sentence && !text.starts_with("SONUS_") && !(text.chars().count() == 3 && text.chars().all(char::is_uppercase)) && !NAMES.contains(&text.as_str()) && !TABLE.contains_key(&text) && !missing.contains(&text) { missing.push(text); }
                }
            }
        }
        assert!(missing.is_empty(), "{} without English:\n{}", missing.len(), missing.join("\n"));
    }
}

//! Daily update of yt-dlp from PyPI (YouTube changes often), into the same folder 1.x used.
use crate::{db::now, net};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

const PACKAGES: &[&str] = &["yt-dlp", "yt-dlp-ejs"];

pub fn version_key(text: &str) -> Vec<u64> { text.trim_start_matches('v').split(['.', '-', '+']).map(|part| part.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)).collect() }

fn installed(engine: &Path, package: &str) -> Vec<(Vec<u64>, PathBuf)> {
    let prefix = package.replace('-', "_") + "-";
    let mut found: Vec<_> = std::fs::read_dir(engine).into_iter().flatten().flatten().filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let version = name.strip_prefix(&prefix)?.strip_suffix("-py3-none-any.whl")?;
        Some((version_key(version), entry.path()))
    }).collect();
    found.sort();
    found
}
/// Copies the wheels that came with Sonus when the folder has none, or older ones.
pub fn install_bundled(bundled: &Path, engine: &Path) -> Result<()> {
    std::fs::create_dir_all(engine)?;
    for package in PACKAGES {
        let Some((version, path)) = installed(bundled, package).pop() else { continue };
        if installed(engine, package).last().is_none_or(|(current, _)| *current < version) { std::fs::copy(&path, engine.join(path.file_name().context("name")?))?; }
    }
    Ok(())
}
/// Returns true when something new was installed (used from the next start of the helper).
pub fn update_engine(engine: &Path, force: bool) -> Result<bool> {
    std::fs::create_dir_all(engine)?;
    let stamp = engine.join("lastcheck.json");
    let last = std::fs::read(&stamp).ok().and_then(|text| serde_json::from_slice::<serde_json::Value>(&text).ok()).and_then(|value| value["time"].as_f64()).unwrap_or(0.0);
    if !force && (0.0..86400.0).contains(&(now() - last)) { return Ok(false); }
    let mut updated = false;
    for package in PACKAGES {
        let details = net::get_json(&format!("https://pypi.org/pypi/{package}/json"))?;
        let version = version_key(details["info"]["version"].as_str().context("version")?);
        let current = installed(engine, package);
        if current.last().is_some_and(|(newest, _)| *newest >= version) { continue; }
        let Some(file) = details["urls"].as_array().into_iter().flatten().find(|file| file["filename"].as_str().is_some_and(|name| name.ends_with("-py3-none-any.whl"))) else { continue };
        let name = file["filename"].as_str().context("name")?;
        if name.contains(['/', '\\', ':']) { bail!("bad file name"); }
        let data = net::get_bytes(file["url"].as_str().context("url")?, 64 << 20)?;
        let digest: String = <sha2::Sha256 as sha2::Digest>::digest(&data).iter().map(|byte| format!("{byte:02x}")).collect();
        if Some(digest.as_str()) != file["digests"]["sha256"].as_str() { bail!("{name}: the download is damaged"); }
        let partial = engine.join("wheel.part");
        std::fs::write(&partial, data)?;
        std::fs::rename(&partial, engine.join(name))?;
        for (_, old) in current { let _ = std::fs::remove_file(old); }
        crate::log!("[Motore] {name} installato");
        updated = true;
    }
    std::fs::write(stamp, serde_json::json!({ "time": now() }).to_string())?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_and_installs_the_bundled_engine() {
        assert!(version_key("v2.0.0") > version_key("1.0.14") && version_key("2026.12.12") > version_key("2026.9.30"));
        let (bundled, engine) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["yt_dlp-2026.12.12-py3-none-any.whl", "yt_dlp_ejs-0.9.0-py3-none-any.whl"] { std::fs::write(bundled.path().join(name), "x").unwrap(); }
        std::fs::write(engine.path().join("yt_dlp-2027.1.1-py3-none-any.whl"), "newer").unwrap();
        install_bundled(bundled.path(), engine.path()).unwrap();
        assert_eq!(std::fs::read_dir(engine.path()).unwrap().count(), 2); // keeps the newer yt-dlp, adds the missing part
    }
}

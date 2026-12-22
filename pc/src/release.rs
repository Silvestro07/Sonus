//! New versions of Sonus, from the releases on GitHub.
use crate::{config::VERSION, net, updates::version_key};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{io::{Read, Write}, path::{Path, PathBuf}};

const LATEST: &str = "https://api.github.com/repos/Silvestro07/Sonus/releases/latest";
#[derive(Clone, Debug, PartialEq)]
pub struct Release { pub version: String, pub notes: String, url: String, size: u64, name: String, sha256: Option<String> }

fn read(release: &Value, current: &str) -> Option<Release> {
    let version = release["tag_name"].as_str()?.trim_start_matches(['v', 'V']).to_owned();
    if version_key(&version) <= version_key(current) { return None; }
    let asset = release["assets"].as_array()?.iter().find(|asset| asset["name"].as_str().is_some_and(|name| { let name = name.to_lowercase(); name.starts_with("sonus_setup") && name.ends_with(".exe") && !name.contains(['/', '\\', ':']) }))?;
    Some(Release { version, notes: release["body"].as_str().unwrap_or_default().trim().to_owned(), url: asset["browser_download_url"].as_str()?.to_owned(), size: asset["size"].as_u64().unwrap_or(0), name: asset["name"].as_str()?.to_owned(), sha256: asset["digest"].as_str().and_then(|text| text.strip_prefix("sha256:")).map(str::to_owned) })
}
/// The newer version, if there is one.
pub fn check() -> Result<Option<Release>> { Ok(read(&net::get_json(LATEST)?, VERSION)) }

/// `progress` gets 0-100 and returns false to stop.
pub fn download(release: &Release, folder: &Path, mut progress: impl FnMut(u32) -> bool) -> Result<PathBuf> {
    use sha2::Digest;
    let (target, partial) = (folder.join(&release.name), folder.join(format!("{}.part", release.name)));
    let mut body = net::agent().get(&release.url).call()?.into_body();
    let (mut input, mut output) = (body.with_config().limit(1 << 30).reader(), std::fs::File::create(&partial)?);
    let (mut digest, mut done, mut block) = (sha2::Sha256::new(), 0u64, vec![0; 256 * 1024]);
    loop {
        let read = input.read(&mut block)?;
        if read == 0 { break; }
        output.write_all(&block[..read])?;
        digest.update(&block[..read]);
        done += read as u64;
        if !progress((done * 100 / release.size.max(done)) as u32) { drop(output); let _ = std::fs::remove_file(&partial); bail!("annullato"); }
    }
    drop(output);
    let digest: String = digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if (release.size > 0 && done != release.size) || release.sha256.as_ref().is_some_and(|wanted| *wanted != digest) { let _ = std::fs::remove_file(&partial); bail!("Download incompleto, riprova"); }
    std::fs::rename(&partial, &target).context("rename")?;
    Ok(target)
}
/// Starts the setup; in a protected folder Windows asks for permission first.
pub fn install(setup: &Path) -> Result<()> {
    let folder = std::env::current_exe()?.parent().context("folder")?.to_owned();
    let probe = folder.join(format!(".sonus_write_test_{}", std::process::id()));
    let writable = std::fs::write(&probe, "ok").is_ok();
    let _ = std::fs::remove_file(&probe);
    if writable { std::process::Command::new(setup).args(["/SILENT", "/NOCANCEL"]).spawn()?; return Ok(()); }
    use windows::{Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL}, core::{HSTRING, w}};
    // SAFETY: every text lives until the call returns
    let code = unsafe { ShellExecuteW(None, w!("runas"), &HSTRING::from(setup), w!("/SILENT /NOCANCEL"), None, SW_SHOWNORMAL) }.0 as isize;
    match code { 33.. => Ok(()), 5 => bail!("Permesso negato: per aggiornare serve cliccare Sì nella finestra di Windows"), code => bail!("Windows non ha avviato l'aggiornamento (codice {code})") }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_only_newer_versions() {
        let release = serde_json::json!({ "tag_name": "v2.1.0", "body": " Novità ", "assets": [{ "name": "Sonus.apk" }, { "name": "Sonus_Setup.exe", "browser_download_url": "https://x/s.exe", "size": 5, "digest": "sha256:ab" }] });
        let found = read(&release, "2.0.9").unwrap();
        assert_eq!((found.version.as_str(), found.notes.as_str(), found.size, found.sha256.as_deref()), ("2.1.0", "Novità", 5, Some("ab")));
        assert_eq!((read(&release, "2.1.0"), read(&serde_json::json!({ "tag_name": "v3.0.0", "assets": [] }), "2.0.0")), (None, None));
    }
}

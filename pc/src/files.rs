//! Audio files: tags, covers, and everything ffmpeg writes (MP3s, cuts, mixes, songs with effects).
use crate::{dsp::{Resampler, Reverb, Stretch, bass_boost, soft_limit}, source::{Source, open_file, quiet}};
use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageFormat};
use lofty::{config::WriteOptions, file::{AudioFile, TaggedFileExt}, picture::{MimeType, Picture, PictureType}, tag::{Accessor, Tag, TagExt}};
use md5::{Digest, Md5};
use regex::Regex;
use std::{ffi::OsString, io::{Cursor, Write}, path::{Path, PathBuf}, process::Stdio, sync::LazyLock};

pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "webm"];

pub fn is_audio(path: &Path) -> bool { path.extension().and_then(|text| text.to_str()).is_some_and(|text| AUDIO_EXTENSIONS.contains(&text.to_ascii_lowercase().as_str())) }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags { pub title: String, pub artist: String, pub album: String, pub duration: f64, pub cover: Option<PathBuf> }

/// Same names as 1.x (MD5 of the picture), so covers are shared with what is already there.
pub fn save_cover(covers: &Path, data: &[u8]) -> Result<PathBuf> {
    if data.is_empty() { bail!("empty cover"); }
    let digest: String = Md5::digest(data).iter().map(|byte| format!("{byte:02x}")).collect();
    let path = covers.join(digest + ".jpg");
    if !path.exists() { std::fs::write(&path, data)?; }
    Ok(path)
}
/// A YouTube thumbnail cut to a square (hqdefault pictures have black bars above and below).
pub fn square_cover(data: &[u8]) -> Result<Vec<u8>> {
    let picture = image::load_from_memory(data)?;
    let (width, height) = (picture.width(), picture.height());
    let mut side = width.min(height);
    if (width as f64 / height.max(1) as f64 - 4.0 / 3.0).abs() < 0.05 { side = (width * 9 / 16).min(height); }
    let square = picture.crop_imm((width - side) / 2, (height - side) / 2, side, side);
    let mut out = Vec::new();
    DynamicImage::from(square.to_rgb8()).write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)?;
    Ok(out)
}

pub fn read_tags(path: &Path, covers: &Path) -> Tags {
    let mut tags = Tags { title: path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(), ..Default::default() };
    if let Ok(file) = lofty::read_from_path(path) {
        tags.duration = file.properties().duration().as_secs_f64();
        if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
            let text = |value: Option<std::borrow::Cow<str>>| value.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty());
            if let Some(title) = text(tag.title()) { tags.title = title; }
            tags.artist = text(tag.artist()).unwrap_or_default();
            tags.album = text(tag.album()).unwrap_or_default();
            tags.cover = tag.pictures().first().and_then(|picture| save_cover(covers, picture.data()).ok());
        }
    }
    if tags.duration <= 0.0 && let Ok(source) = open_file(path, None) { tags.duration = source.duration().unwrap_or(0.0); }
    if tags.artist.is_empty() && let Some((artist, title)) = tags.title.split_once(" - ") { (tags.artist, tags.title) = (artist.trim().to_owned(), title.trim().to_owned()); }
    tags
}
/// Every audio file in `paths` (folders included), with its tags; copied into `copy_to` when given.
pub fn read_for_import(paths: &[PathBuf], covers: &Path, copy_to: Option<&Path>) -> Vec<(PathBuf, Tags)> {
    let mut waiting = paths.to_vec();
    let mut found = Vec::new();
    while let Some(path) = waiting.pop() {
        if path.is_dir() { waiting.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink())).map(|entry| entry.path())); }
        else if is_audio(&path) { found.push(path); }
    }
    found.sort();
    found.into_iter().map(|path| {
        let tags = read_tags(&path, covers);
        let copied = copy_to.filter(|folder| !path.starts_with(folder)).and_then(|folder| {
            let target = unique_path(folder, path.file_stem()?.to_str()?, path.extension()?.to_str()?);
            std::fs::copy(&path, &target).ok().map(|_| target)
        });
        (copied.unwrap_or(path), tags)
    }).collect()
}
pub fn write_tags(path: &Path, title: &str, artist: &str, album: &str, cover: Option<&Path>) -> Result<()> {
    let file = lofty::read_from_path(path)?;
    let mut tag = file.primary_tag().cloned().unwrap_or_else(|| Tag::new(file.primary_tag_type()));
    tag.set_title(title.into());
    tag.set_artist(artist.into());
    tag.set_album(album.into());
    if let Some(cover) = cover.and_then(|path| std::fs::read(path).ok()) {
        tag.remove_picture_type(PictureType::CoverFront);
        let kind = if cover.starts_with(b"\x89PNG") { MimeType::Png } else { MimeType::Jpeg };
        tag.push_picture(Picture::unchecked(cover).pic_type(PictureType::CoverFront).mime_type(kind).build());
    }
    tag.save_to_path(path, WriteOptions::default())?;
    Ok(())
}

/// "Artist - Title (Official Video)" -> ("Artist", "Title"); without a dash the channel is the artist.
pub fn split_artist_title(title: &str, channel: &str) -> (String, String) {
    static NOISE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*[(\[][^)\]]*(official|video|audio|lyrics?|testo|visualizer|hd|4k|mv)[^)\]]*[)\]]").expect("regex"));
    static CHANNEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*(- Topic|VEVO|Official)$").expect("regex"));
    let clean = NOISE.replace_all(title, "").trim().to_owned();
    if let Some((artist, name)) = clean.split_once(" - ") { return (artist.trim().into(), name.trim().into()); }
    (CHANNEL.replace(channel, "").trim().into(), if clean.is_empty() { title.into() } else { clean })
}
pub fn safe_name(text: &str, fallback: &str) -> String {
    let clean: String = text.chars().map(|letter| if letter.is_control() || "\\/:*?\"<>|".contains(letter) { ' ' } else { letter }).collect();
    let clean: String = clean.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches([' ', '.']).chars().take(150).collect();
    if clean.is_empty() { fallback.into() } else { clean }
}
pub fn unique_path(folder: &Path, name: &str, extension: &str) -> PathBuf {
    let extension = format!(".{}", extension.trim_start_matches('.'));
    (1..).map(|number| folder.join(if number == 1 { format!("{name}{extension}") } else { format!("{name} ({number}){extension}") })).find(|path| !path.exists()).expect("endless names")
}

pub fn ffmpeg(program: &Path, arguments: &[OsString]) -> Result<()> {
    let result = quiet(program).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]).args(arguments).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().context("ffmpeg")?;
    if !result.status.success() { bail!("{}", last_words(&result.stderr)); }
    Ok(())
}
fn last_words(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    let text = text.trim();
    if text.is_empty() { "Errore FFmpeg".into() } else { text.chars().skip(text.chars().count().saturating_sub(600)).collect() }
}
macro_rules! arguments { ($($part:expr),* $(,)?) => { vec![$(OsString::from($part)),*] } }

pub fn encoding(output: &Path, quality: &str) -> Vec<OsString> {
    let rate = format!("{}k", quality.parse::<u32>().unwrap_or(192).clamp(64, 320));
    match output.extension().and_then(|text| text.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "mp3" => arguments!["-c:a", "libmp3lame", "-b:a", rate],
        "wav" => arguments!["-c:a", "pcm_s16le"],
        "flac" => arguments!["-c:a", "flac"],
        "m4a" | "aac" => arguments!["-c:a", "aac", "-b:a", rate],
        _ => vec![],
    }
}
pub fn to_mp3(program: &Path, input: &Path, output: &Path, quality: &str) -> Result<()> {
    let mut list = arguments!["-i", input, "-vn", "-map_metadata", "-1"];
    list.extend(encoding(output, quality));
    list.push(output.into());
    ffmpeg(program, &list)
}

/// Peaks 0..1 for the cut and mix windows, plus the length in seconds.
pub fn waveform(program: &Path, path: &Path, bins: usize) -> Result<(Vec<f32>, f64)> {
    let mut source = open_file(path, Some(program))?;
    let (mut coarse, mut rate, mut frames) = (Vec::<f32>::new(), 48000, 0usize);
    const STEP: usize = 256;
    while let Some(block) = source.next()? {
        rate = block.rate;
        for frame in block.samples.chunks_exact(2) {
            if frames / STEP >= coarse.len() { coarse.push(0.0); }
            let peak = coarse.last_mut().expect("just added");
            *peak = peak.max((frame[0] + frame[1]).abs() * 0.5);
            frames += 1;
        }
    }
    let top = coarse.iter().copied().fold(0.0f32, f32::max).max(1e-6);
    let peaks = (0..bins).map(|bin| {
        let (from, to) = (bin * coarse.len() / bins, ((bin + 1) * coarse.len()).div_ceil(bins));
        coarse.get(from..to).unwrap_or(&[]).iter().copied().fold(0.0, f32::max) / top
    }).collect();
    Ok((peaks, frames as f64 / rate as f64))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Cut { pub start_ms: i64, pub end_ms: i64, pub remove: bool, pub fade_in_ms: i64, pub fade_out_ms: i64 }

pub fn cut(program: &Path, input: &Path, output: &Path, cut: Cut, length: f64, quality: &str) -> Result<()> {
    let (start, end) = (cut.start_ms.max(0) as f64 / 1000.0, cut.end_ms.max(cut.start_ms) as f64 / 1000.0);
    let (mut graph, result) = if cut.remove {
        (format!("[0:a]atrim=0:{start},asetpts=PTS-STARTPTS[a0];[0:a]atrim=start={end},asetpts=PTS-STARTPTS[a1];[a0][a1]concat=n=2:v=0:a=1"), length - (end - start))
    } else { (format!("[0:a]atrim={start}:{end},asetpts=PTS-STARTPTS"), end - start) };
    if result < 0.05 { bail!("Non resta niente della canzone"); }
    if cut.fade_in_ms > 0 { graph += &format!(",afade=t=in:st=0:d={}", cut.fade_in_ms as f64 / 1000.0); }
    if cut.fade_out_ms > 0 { let fade = cut.fade_out_ms as f64 / 1000.0; graph += &format!(",afade=t=out:st={}:d={fade}", (result - fade).max(0.0)); }
    let mut list = arguments!["-i", input, "-filter_complex", graph + "[out]", "-map", "[out]", "-map_metadata", "0"];
    list.extend(encoding(output, quality));
    list.push(output.into());
    ffmpeg(program, &list)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clip { pub path: PathBuf, pub start_ms: i64, pub end_ms: i64, pub position_ms: i64, pub fade_in_ms: i64, pub fade_out_ms: i64, pub volume: f64 }
impl Clip {
    pub fn length(&self) -> i64 { self.end_ms - self.start_ms }
    pub fn finish(&self) -> i64 { self.position_ms + self.length() }
}
/// Overlapping clips play together; a limiter prevents distortion. `range` renders only a part (the preview).
pub fn mix(program: &Path, clips: &[Clip], output: &Path, range: Option<(i64, i64)>, quality: &str) -> Result<()> {
    let total = clips.iter().map(Clip::finish).max().unwrap_or(0);
    let (from, to) = range.map_or((0, total), |(from, to)| (from.max(0), to.min(total)));
    let chosen: Vec<&Clip> = clips.iter().filter(|clip| clip.position_ms < to && clip.finish() > from).collect();
    if to - from < 50 || chosen.is_empty() { bail!("Il mix è vuoto"); }
    let seconds = |milliseconds: i64| format!("{:.3}", milliseconds as f64 / 1000.0);
    let (mut list, mut parts) = (Vec::new(), Vec::new());
    for (index, clip) in chosen.iter().enumerate() {
        let length = clip.length();
        let (fade_in, fade_out, at) = (clip.fade_in_ms.clamp(0, length), clip.fade_out_ms.clamp(0, length), clip.position_ms.max(0));
        let mut chain = format!("[{index}:a]aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo,atrim=start={}:end={},asetpts=PTS-STARTPTS,volume={:.3}", seconds(clip.start_ms), seconds(clip.end_ms), clip.volume.max(0.0));
        if fade_in > 0 { chain += &format!(",afade=t=in:st=0:d={}:curve=qsin", seconds(fade_in)); }
        if fade_out > 0 { chain += &format!(",afade=t=out:st={}:d={}:curve=qsin", seconds(length - fade_out), seconds(fade_out)); }
        if at > 0 { chain += &format!(",adelay={at}|{at}"); }
        // Every clip lasts the whole mix: amix then keeps one fixed gain, given back by "volume"
        parts.push(format!("{chain},apad=whole_dur={}[c{index}]", seconds(total)));
        list.extend(arguments!["-i", &clip.path]);
    }
    let count = chosen.len();
    let joined: String = (0..count).map(|index| format!("[c{index}]")).collect();
    let mixed = if count > 1 { format!("{joined}amix=inputs={count}:duration=longest:dropout_transition=0,volume={count},") } else { joined };
    parts.push(format!("{mixed}alimiter=limit=0.97:level=0,atrim=start={}:end={},asetpts=PTS-STARTPTS[out]", seconds(from), seconds(to)));
    list.extend(arguments!["-filter_complex", parts.join(";"), "-map", "[out]"]);
    list.extend(encoding(output, quality));
    list.push(output.into());
    ffmpeg(program, &list)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effects { pub rate: f64, pub keep_pitch: bool, pub reverb: f64, pub room: f64, pub bass: f64 }
impl Default for Effects { fn default() -> Self { Self { rate: 1.0, keep_pitch: true, reverb: 0.0, room: 1.8, bass: 0.0 } } }

/// Writes the song with its effects, using the player's own sound code so the file sounds the same.
pub fn render_effects(program: &Path, mut source: Box<dyn Source>, output: &Path, effects: Effects, quality: &str) -> Result<()> {
    const RATE: f64 = 48000.0;
    let mut child = quiet(program).args(["-hide_banner", "-loglevel", "error", "-y", "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"]).args(encoding(output, quality)).arg(output)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().context("ffmpeg")?;
    let mut pipe = child.stdin.take().context("ffmpeg")?;
    let pitch = if effects.keep_pitch { 1.0 } else { effects.rate };
    let mut stretch = (effects.keep_pitch && (effects.rate - 1.0).abs() > 0.001).then(|| Stretch::new(effects.rate, RATE));
    let mut bass = bass_boost(effects.bass, RATE);
    let mut reverb = (effects.reverb > 0.001).then(|| Reverb::new(effects.reverb as f32, effects.room, RATE));
    let mut resampler: Option<(u32, Resampler)> = None;
    let mut write = |mut samples: Vec<f32>| -> Result<()> {
        if let Some(filter) = &mut bass { filter.process(&mut samples); }
        if let Some(reverb) = &mut reverb { reverb.process(&mut samples); }
        soft_limit(&mut samples);
        Ok(pipe.write_all(&samples.iter().flat_map(|sample| sample.to_le_bytes()).collect::<Vec<u8>>())?)
    };
    let result = (|| {
        while let Some(block) = source.next()? {
            if resampler.as_ref().is_none_or(|(rate, _)| *rate != block.rate) { resampler = Some((block.rate, Resampler::new(block.rate as f64 / RATE * pitch))); }
            let mut samples = Vec::new();
            resampler.as_mut().expect("just set").1.process(&block.samples, &mut samples);
            if let Some(stretch) = &mut stretch { let input = std::mem::take(&mut samples); stretch.process(&input, &mut samples); }
            write(samples)?;
        }
        // The room keeps sounding after the last note
        if effects.reverb > 0.001 { for _ in 0..(effects.room * RATE / 4800.0) as usize { write(vec![0.0; 9600])?; } }
        anyhow::Ok(())
    })();
    drop(pipe);
    let finished = child.wait_with_output()?;
    if !finished.status.success() { bail!("{}", last_words(&finished.stderr)); }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Option<(PathBuf, PathBuf, tempfile::TempDir)> {
        let found = std::env::var_os("SONUS_TEST_MEDIA").zip(std::env::var_os("SONUS_TEST_FFMPEG"));
        if found.is_none() { eprintln!("SKIPPED: no SONUS_TEST_MEDIA"); }
        found.map(|(media, program)| (media.into(), program.into(), tempfile::tempdir().unwrap()))
    }
    fn length(path: &Path) -> f64 {
        let mut source = open_file(path, None).unwrap();
        let mut seconds = 0.0;
        while let Some(block) = source.next().unwrap() { seconds += block.samples.len() as f64 / 2.0 / block.rate as f64; }
        seconds
    }

    #[test]
    fn names_like_the_old_version() {
        let split = |title, channel| { let (artist, title) = split_artist_title(title, channel); format!("{artist}|{title}") };
        assert_eq!(split("Artist - Song (Official Video) [HD]", "x"), "Artist|Song");
        assert_eq!(split("Song (Lyrics)", "Somebody - Topic"), "Somebody|Song");
        assert_eq!(split("Song (feat. Me)", "SomebodyVEVO"), "Somebody|Song (feat. Me)");
        assert_eq!(safe_name("  a/b: c?  .", "x"), "a b c");
        assert_eq!(safe_name("???", "audio"), "audio");
    }
    #[test]
    fn tags_and_covers_survive_a_round_trip() {
        let Some((media, _, folder)) = setup() else { return };
        let mut picture = Vec::new();
        DynamicImage::new_rgb8(480, 360).write_to(&mut Cursor::new(&mut picture), ImageFormat::Png).unwrap();
        let cover = save_cover(folder.path(), &square_cover(&picture).unwrap()).unwrap();
        assert_eq!(image::open(&cover).map(|picture| (picture.width(), picture.height())).unwrap(), (270, 270));
        for name in ["tone.mp3", "tone.m4a", "tone.flac", "tone.ogg"] {
            let path = folder.path().join(name);
            std::fs::copy(media.join(name), &path).unwrap();
            write_tags(&path, "Città è", "Artista", "Album", Some(&cover)).unwrap();
            let tags = read_tags(&path, folder.path());
            assert_eq!((tags.title.as_str(), tags.artist.as_str(), tags.album.as_str(), tags.cover.as_ref()), ("Città è", "Artista", "Album", Some(&cover)), "{name}");
            assert!((tags.duration - 6.0).abs() < 0.1, "{name}: {}", tags.duration);
            assert!((length(&path) - 6.0).abs() < 0.1, "{name} no longer plays");
        }
    }
    #[test]
    fn cuts_mixes_and_bakes_effects() {
        let Some((media, program, folder)) = setup() else { return };
        let (input, out) = (media.join("tone.flac"), |name: &str| folder.path().join(name));
        let close = |name: &str, wanted: f64| { let seconds = length(&out(name)); assert!((seconds - wanted).abs() < 0.12, "{name}: {seconds} instead of {wanted}"); };
        cut(&program, &input, &out("part.mp3"), Cut { start_ms: 1000, end_ms: 3500, fade_in_ms: 200, fade_out_ms: 200, remove: false }, 6.0, "192").unwrap();
        cut(&program, &input, &out("rest.wav"), Cut { start_ms: 1000, end_ms: 3500, remove: true, fade_out_ms: 300, ..Default::default() }, 6.0, "192").unwrap();
        let clip = |position_ms| Clip { path: input.clone(), start_ms: 0, end_ms: 4000, position_ms, fade_in_ms: 500, fade_out_ms: 500, volume: 1.0 };
        mix(&program, &[clip(0), clip(3000)], &out("mix.flac"), None, "192").unwrap();
        mix(&program, &[clip(0), clip(3000)], &out("preview.wav"), Some((2500, 4500)), "192").unwrap();
        render_effects(&program, open_file(&input, None).unwrap(), &out("slow.mp3"), Effects { rate: 0.8, reverb: 0.3, room: 1.0, ..Default::default() }, "192").unwrap();
        for (name, wanted) in [("part.mp3", 2.5), ("rest.wav", 3.5), ("mix.flac", 7.0), ("preview.wav", 2.0), ("slow.mp3", 8.5)] { close(name, wanted); }
        let (peaks, seconds) = waveform(&program, &input, 100).unwrap();
        assert!(peaks.len() == 100 && (seconds - 6.0).abs() < 0.1 && peaks[50] > 0.8);
    }
}

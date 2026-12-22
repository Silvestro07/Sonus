//! Where the sound comes from: a file, or a stream still being downloaded. Decoded a little at a time.
use anyhow::{Context, Result, anyhow, bail};
use std::{io::Read, path::{Path, PathBuf}, process::{Child, Command, Stdio}};
use symphonia::core::{
    codecs::audio::{AudioDecoder, AudioDecoderOptions}, errors::Error,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream}, meta::MetadataOptions, units::{Time, TimeBase, Timestamp},
};

/// Decoded interleaved stereo starting at `start` seconds.
pub struct Block { pub start: f64, pub rate: u32, pub samples: Vec<f32> }

pub trait Source: Send {
    /// None = end of the song.
    fn next(&mut self) -> Result<Option<Block>>;
    fn seek(&mut self, seconds: f64) -> Result<()>;
    fn duration(&self) -> Option<f64>;
}

/// Opens a file with the built-in decoders, or with ffmpeg for the formats they don't know (opus, wma...).
pub fn open_file(path: &Path, ffmpeg: Option<&Path>) -> Result<Box<dyn Source>> {
    let file = std::fs::File::open(path).with_context(|| path.display().to_string())?;
    let extension = path.extension().and_then(|text| text.to_str()).unwrap_or("");
    let again = path.to_owned();
    drop(file);
    match Native::open(Box::new(move || Ok(Box::new(std::fs::File::open(&again)?))), extension) {
        Ok(source) => Ok(Box::new(source)),
        Err(error) => match ffmpeg {
            Some(program) => Ok(Box::new(Ffmpeg::open(program, path)?)),
            None => Err(error),
        },
    }
}

/// Opens the same media again (a reader that reached the end of an M4A cannot go back).
pub type Reopen = Box<dyn Fn() -> Result<Box<dyn MediaSource>> + Send>;

pub struct Native {
    reopen: Reopen, extension: String, ended: bool,
    format: Box<dyn FormatReader>, decoder: Box<dyn AudioDecoder>, track: u32, base: TimeBase,
    duration: Option<f64>, skip_to: Option<f64>, scratch: Vec<f32>,
}

impl Native {
    pub fn open(reopen: Reopen, extension: &str) -> Result<Self> {
        let media = reopen()?;
        let mut hint = Hint::new();
        if !extension.is_empty() { hint.with_extension(extension); }
        let stream = MediaSourceStream::new(media, Default::default());
        let format = symphonia::default::get_probe().probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())?;
        let track = format.first_track_known_codec(TrackType::Audio).ok_or_else(|| anyhow!("no audio track"))?;
        let parameters = track.codec_params.as_ref().and_then(|parameters| parameters.audio()).ok_or_else(|| anyhow!("unknown codec"))?;
        let decoder = symphonia::default::get_codecs().make_audio_decoder(parameters, &AudioDecoderOptions::default())?;
        let base = track.time_base.or_else(|| parameters.sample_rate.and_then(TimeBase::try_from_recip)).ok_or_else(|| anyhow!("no time base"))?;
        let duration = track.num_frames.zip(parameters.sample_rate).map(|(frames, rate)| frames as f64 / rate as f64)
            .or_else(|| track.duration.and_then(|time| base.calc_time(Timestamp::new(time.get() as i64))).map(|time| time.as_secs_f64()));
        let track = track.id;
        Ok(Self { reopen, extension: extension.to_owned(), ended: false, format, decoder, track, base, duration, skip_to: None, scratch: Vec::new() })
    }
}

impl Source for Native {
    fn next(&mut self) -> Result<Option<Block>> {
        let mut broken = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => { self.ended = true; return Ok(None); }
                Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => { self.ended = true; return Ok(None); }
                Err(Error::ResetRequired) => { self.decoder.reset(); continue; }
                Err(error) => return Err(error.into()),
            };
            if packet.track_id != self.track { continue; }
            let mut start = self.base.calc_time_saturating(packet.pts).as_secs_f64();
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                // One damaged packet is a tiny gap, a whole damaged file is an error
                Err(Error::DecodeError(message)) => { broken += 1; if broken > 200 { bail!("{message}"); } continue; }
                Err(error) => return Err(error.into()),
            };
            let (rate, channels) = (decoded.spec().rate(), decoded.spec().channels().count());
            if decoded.frames() == 0 || channels == 0 { continue; }
            decoded.copy_to_vec_interleaved(&mut self.scratch);
            let mut samples = to_stereo(&self.scratch, channels);
            if let Some(target) = self.skip_to {
                let skip = ((target - start) * rate as f64).round().max(0.0) as usize;
                if skip >= samples.len() / 2 { continue; }
                samples.drain(..skip * 2);
                start += skip as f64 / rate as f64;
                self.skip_to = None;
            }
            return Ok(Some(Block { start, rate, samples }));
        }
    }
    fn seek(&mut self, seconds: f64) -> Result<()> {
        if self.ended {
            let (reopen, extension) = (std::mem::replace(&mut self.reopen, Box::new(|| bail!("closed"))), std::mem::take(&mut self.extension));
            *self = Self::open(reopen, &extension)?;
        }
        // A bit earlier: AAC and MP3 need the previous packets to sound right, the extra is skipped
        let time = Time::try_from_secs_f64((seconds - 0.1).max(0.0)).ok_or_else(|| anyhow!("bad time"))?;
        self.format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track) })?;
        self.decoder.reset();
        self.skip_to = Some(seconds);
        Ok(())
    }
    fn duration(&self) -> Option<f64> { self.duration }
}

fn to_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        1 => samples.iter().flat_map(|sample| [*sample; 2]).collect(),
        2 => samples.to_vec(),
        // 5.1 and friends: front left/right, plus centre (and the rest) shared
        _ => samples.chunks_exact(channels).flat_map(|frame| {
            let shared = frame[2..].iter().sum::<f32>() * 0.5 / (channels - 2) as f32;
            [frame[0] * 0.8 + shared, frame[1] * 0.8 + shared]
        }).collect(),
    }
}

pub fn quiet(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // no console window
    command
}

pub struct Ffmpeg { program: PathBuf, path: Input, child: Child, start: f64, frames: u64, duration: Option<f64> }

impl Ffmpeg {
    const RATE: u32 = 48000;
    /// Decodes something still arriving. The light YouTube format (HE-AAC) needs this to sound right.
    pub fn open_stream(program: &Path, reopen: Reopen, duration: Option<f64>) -> Result<Self> {
        let path = Input::Stream(reopen);
        Ok(Self { program: program.into(), child: Self::run(program, &path, 0.0)?, path, start: 0.0, frames: 0, duration })
    }
    fn open(program: &Path, path: &Path) -> Result<Self> {
        // `ffmpeg -i` without an output prints the details and exits with an error: that is expected
        let text = quiet(program).args(["-hide_banner", "-i"]).arg(path).stdin(Stdio::null()).output()?.stderr;
        let text = String::from_utf8_lossy(&text).into_owned();
        if !text.contains("Audio:") { bail!("no audio in {}", path.display()); }
        let duration = text.split("Duration: ").nth(1).and_then(|rest| {
            let mut parts = rest.split(',').next()?.trim().split(':').map(|part| part.parse::<f64>().ok());
            Some(parts.next()?? * 3600.0 + parts.next()?? * 60.0 + parts.next()??)
        });
        let path = Input::File(path.into());
        Ok(Self { program: program.into(), child: Self::run(program, &path, 0.0)?, path, start: 0.0, frames: 0, duration })
    }
    fn run(program: &Path, path: &Input, start: f64) -> Result<Child> {
        let mut command = quiet(program);
        command.args(["-nostdin", "-v", "error"]);
        let after = ["-vn", "-ac", "2", "-ar", "48000", "-f", "f32le", "-"];
        let start = format!("{start:.6}");
        match path {
            Input::File(path) => { command.args(["-ss", &start, "-i"]).arg(path).stdin(Stdio::null()); }
            // A pipe cannot jump: ffmpeg decodes from the beginning and drops what comes before
            Input::Stream(_) => { command.args(["-probesize", "65536", "-analyzeduration", "500000", "-i", "pipe:0", "-ss", &start]).stdin(Stdio::piped()); }
        }
        let mut child = command.args(after).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        if let Some(messages) = child.stderr.take() {
            std::thread::spawn(move || for line in std::io::BufRead::lines(std::io::BufReader::new(messages)).map_while(Result::ok) { crate::log!("[ffmpeg] {line}"); });
        }
        if let Input::Stream(reopen) = path {
            let (mut media, mut pipe) = (reopen()?, child.stdin.take().context("ffmpeg input")?);
            std::thread::spawn(move || { match std::io::copy(&mut media, &mut pipe) { Ok(count) => crate::log!("[Audio] ffmpeg ha ricevuto {count} byte"), Err(error) => crate::log!("[Audio] verso ffmpeg: {error}") } });
        }
        Ok(child)
    }
}
enum Input { File(PathBuf), Stream(Reopen) }
impl Source for Ffmpeg {
    fn next(&mut self) -> Result<Option<Block>> {
        let mut bytes = Vec::with_capacity(32768);
        self.child.stdout.as_mut().context("ffmpeg output")?.by_ref().take(32768).read_to_end(&mut bytes)?;
        let samples: Vec<f32> = bytes.chunks_exact(8).flat_map(|frame| [
            f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]), f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]])]).collect();
        if samples.is_empty() { return Ok(None); }
        let start = self.start + self.frames as f64 / Self::RATE as f64;
        self.frames += samples.len() as u64 / 2;
        Ok(Some(Block { start, rate: Self::RATE, samples }))
    }
    fn seek(&mut self, seconds: f64) -> Result<()> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = Self::run(&self.program, &self.path, seconds)?;
        (self.start, self.frames) = (seconds, 0);
        Ok(())
    }
    fn duration(&self) -> Option<f64> { self.duration }
}
impl Drop for Ffmpeg {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs SONUS_TEST_MEDIA (a folder with 6 s test tones made by ffmpeg) and SONUS_TEST_FFMPEG.
    fn check(name: &str, with_ffmpeg: bool) {
        let Some(folder) = std::env::var_os("SONUS_TEST_MEDIA") else { eprintln!("SKIPPED: no SONUS_TEST_MEDIA"); return };
        let ffmpeg = std::env::var_os("SONUS_TEST_FFMPEG").map(PathBuf::from).filter(|_| with_ffmpeg);
        let mut source = open_file(&Path::new(&folder).join(name), ffmpeg.as_deref()).unwrap();
        // The length written in a split M4A covers only its first piece: the engine uses the known one instead
        assert!(name == "fragmented.m4a" || (source.duration().unwrap() - 6.0).abs() < 0.15, "{:?}", source.duration());
        let (mut frames, mut rate) = (0, 0);
        while let Some(block) = source.next().unwrap() { frames += block.samples.len() / 2; rate = block.rate; }
        assert!((frames as f64 / rate as f64 - 6.0).abs() < 0.15, "{frames} at {rate}");
        source.seek(3.5).unwrap();
        let block = source.next().unwrap().unwrap();
        assert!((block.start - 3.5).abs() < 0.001, "{}", block.start);
        assert!(block.samples.iter().any(|sample| sample.abs() > 0.05));
    }
    #[test] fn mp3() { check("tone.mp3", false); }
    #[test] fn m4a() { check("tone.m4a", false); }
    #[test] fn youtube_style_m4a() { check("fragmented.m4a", false); }
    #[test] fn flac() { check("tone.flac", false); }
    #[test] fn ogg() { check("tone.ogg", false); }
    #[test] fn opus_through_ffmpeg() { check("tone.opus", true); }
}

//! Playback: every song has a decoding thread that stays a fraction of a second ahead, the sound card callback only mixes.
use crate::{dsp::*, source::Source};
use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{collections::VecDeque, sync::{Arc, Condvar, Mutex, MutexGuard, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const AHEAD_SECONDS: f64 = 0.35;
const FADE_IN: f64 = 0.25;
const FADE_OUT: f64 = 2.0;
const CUE_SECONDS: f64 = 0.035;

pub type Opener = Box<dyn FnOnce() -> Result<Box<dyn Source>> + Send>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) }

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Speed { pub rate: f64, pub keep_pitch: bool }
impl Default for Speed { fn default() -> Self { Self { rate: 1.0, keep_pitch: true } } }

struct Chunk { start: f64, samples: Vec<f32> }

struct Control {
    queue: VecDeque<Chunk>, queued: usize, taken: usize,
    seek: Option<f64>, speed: Speed, restart: bool, looped: Option<(f64, f64)>,
    position: f64, duration: f64, finished: bool, loaded: bool, error: Option<String>, stop: bool,
}
struct Voice { control: Mutex<Control>, wake: Condvar }

impl Voice {
    fn start(opener: Opener, at: f64, duration: f64, speed: Speed, rate: f64) -> Arc<Self> {
        let voice = Arc::new(Voice { wake: Condvar::new(), control: Mutex::new(Control {
            queue: VecDeque::new(), queued: 0, taken: 0, seek: (at > 0.0).then_some(at), speed, restart: false, looped: None,
            position: at, duration, finished: false, loaded: false, error: None, stop: false }) });
        let worker = voice.clone();
        std::thread::Builder::new().name("decoder".into()).spawn(move || {
            if let Err(error) = worker.decode(opener, rate) {
                let mut control = lock(&worker.control);
                if !control.stop { control.error = Some(format!("{error:#}")); }
            }
        }).expect("decoder thread");
        voice
    }

    fn decode(&self, opener: Opener, out_rate: f64) -> Result<()> {
        let mut source = opener()?;
        if let Some(duration) = source.duration().filter(|seconds| *seconds > 0.0) {
            let mut control = lock(&self.control);
            // Split M4A files (YouTube) may declare only their first piece
            if duration > control.duration * 0.8 { control.duration = duration; }
        }
        let mut chain: Option<(u32, Resampler, Option<Stretch>)> = None;
        loop {
            let (looped, speed);
            {
                let mut control = lock(&self.control);
                let limit = (AHEAD_SECONDS * out_rate) as usize;
                while !control.stop && control.seek.is_none() && !control.restart && (control.finished || control.queued >= limit) {
                    control = self.wake.wait(control).unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                if control.stop { return Ok(()); }
                let restart = std::mem::take(&mut control.restart).then_some(control.position);
                speed = control.speed;
                looped = control.looped;
                if let Some(target) = control.seek.take().or(restart) {
                    control.queue.clear();
                    (control.queued, control.taken, control.finished) = (0, 0, false);
                    control.position = target;
                    chain = None;
                    drop(control);
                    if let Err(error) = source.seek(target) {
                        // Past the end: treat it as finished instead of failing the song
                        let mut control = lock(&self.control);
                        if control.duration > 0.0 && target >= control.duration - 1.0 { control.finished = true; control.loaded = true; continue; }
                        return Err(error);
                    }
                }
            }
            let block = source.next()?;
            let mut jump = None;
            let block = match (block, looped) {
                (Some(mut block), Some((from, to))) if block.start < to => {
                    let keep = ((to - block.start) * block.rate as f64) as usize * 2;
                    if keep <= block.samples.len() { block.samples.truncate(keep); jump = Some(from); }
                    Some(block)
                }
                // Already past B (the user jumped there): play on normally, as 1.x did not trap the listener
                (Some(block), _) => Some(block),
                (None, Some((from, _))) => { jump = Some(from); None }
                (None, None) => None,
            };
            let Some(block) = block else {
                if let Some(from) = jump { source.seek(from)?; continue; }
                let mut control = lock(&self.control);
                if control.seek.is_none() && !control.restart { control.finished = true; control.loaded = true; }
                continue;
            };
            let same = chain.as_ref().is_some_and(|(rate, ..)| *rate == block.rate);
            if !same {
                let pitch = if speed.keep_pitch { 1.0 } else { speed.rate };
                let stretch = (speed.keep_pitch && (speed.rate - 1.0).abs() > 0.001).then(|| Stretch::new(speed.rate, out_rate));
                chain = Some((block.rate, Resampler::new(block.rate as f64 / out_rate * pitch), stretch));
            }
            let (_, resampler, stretch) = chain.as_mut().expect("just created");
            let mut samples = Vec::new();
            if block.rate as f64 == out_rate && (speed.keep_pitch || (speed.rate - 1.0).abs() < 0.001) { samples = block.samples; } else { resampler.process(&block.samples, &mut samples); }
            if let Some(stretch) = stretch { let input = std::mem::take(&mut samples); stretch.process(&input, &mut samples); }
            if !samples.is_empty() {
                let mut control = lock(&self.control);
                // A seek or speed change arrived meanwhile: this audio is already old
                if control.seek.is_none() && !control.restart {
                    control.queued += samples.len() / 2;
                    control.queue.push_back(Chunk { start: block.start, samples });
                    control.loaded = true;
                }
            }
            if let Some(from) = jump { source.seek(from)?; }
        }
    }

    /// Adds into `out`; returns (frames written, position before, finished).
    fn take(&self, out: &mut [f32], out_rate: f64) -> (usize, f64, bool) {
        let mut control = lock(&self.control);
        let before = control.position;
        if control.seek.is_some() { return (0, before, false); }
        let mut written = 0;
        while written < out.len() {
            let taken = control.taken;
            let rate = control.speed.rate;
            let Some(chunk) = control.queue.front() else { break };
            let count = (chunk.samples.len() - taken).min(out.len() - written);
            out[written..written + count].copy_from_slice(&chunk.samples[taken..taken + count]);
            let position = chunk.start + (taken + count) as f64 / 2.0 / out_rate * rate;
            let empty = taken + count == chunk.samples.len();
            control.position = position;
            if control.duration > 0.0 && position > control.duration + 0.5 { control.duration = 0.0; }
            written += count;
            control.queued -= count / 2;
            control.taken += count;
            if empty { control.queue.pop_front(); control.taken = 0; }
        }
        let finished = control.finished && control.queue.is_empty() && !control.restart;
        drop(control);
        self.wake.notify_one();
        (written / 2, before, finished)
    }
    fn change(&self, action: impl FnOnce(&mut Control)) { action(&mut lock(&self.control)); self.wake.notify_one(); }
}

struct Playing { voice: Arc<Voice>, gain: f64, fade: Option<(f64, f64)>, ended: bool }

/// Everything the sound card callback needs.
struct Mixer {
    rate: f64, current: Option<Playing>, leaving: Vec<Playing>, playing: bool, ramp: f32,
    volume: f32, level: f32, balance: f32, song_fades: bool,
    eq: Vec<Biquad>, preamp: f32, bass: Option<Biquad>, reverb: Option<Reverb>,
    cues: Vec<(f64, bool)>, heard_frames: u64, recent: VecDeque<f32>, scratch: Vec<f32>,
}

impl Mixer {
    fn new(rate: f64) -> Self {
        Self { rate, current: None, leaving: Vec::new(), playing: false, ramp: 0.0, volume: 0.7, level: 0.7, balance: 0.0, song_fades: true,
            eq: Vec::new(), preamp: 1.0, bass: None, reverb: None, cues: Vec::new(), heard_frames: 0,
            recent: VecDeque::from(vec![0.0; SPECTRUM_SIZE]), scratch: Vec::new() }
    }

    fn render(&mut self, out: &mut [f32], latency: f64) {
        out.fill(0.0);
        let frames = out.len() / 2;
        if self.playing || self.ramp > 0.0 {
            self.scratch.resize(out.len(), 0.0);
            let (rate, song_fades) = (self.rate, self.song_fades);
            if let Some(current) = &mut self.current {
                let (count, before, finished) = current.voice.take(&mut self.scratch, rate);
                let (duration, looped, speed) = { let control = lock(&current.voice.control); (control.duration, control.looped.is_some(), control.speed.rate) };
                for index in 0..count {
                    if let Some((step, target)) = current.fade {
                        current.gain += step;
                        if (step > 0.0) == (current.gain >= target) { current.gain = target; current.fade = None; }
                    }
                    let mut gain = current.gain;
                    if song_fades && !looped {
                        let position = before + index as f64 / rate * speed;
                        gain *= (position / FADE_IN).clamp(0.0, 1.0);
                        if duration > 0.0 { gain *= ((duration - position) / FADE_OUT).clamp(0.0, 1.0); }
                    }
                    out[index * 2] = self.scratch[index * 2] * gain as f32;
                    out[index * 2 + 1] = self.scratch[index * 2 + 1] * gain as f32;
                }
                if self.playing { self.heard_frames += count as u64; }
                current.ended |= finished;
            }
            let scratch = &mut self.scratch;
            self.leaving.retain_mut(|old| {
                let (count, _, finished) = old.voice.take(scratch, rate);
                let step = old.fade.map_or(-1.0, |fade| fade.0);
                for (frame, add) in out.chunks_exact_mut(2).zip(scratch.chunks_exact(2)).take(count) {
                    old.gain = (old.gain + step).max(0.0);
                    frame[0] += add[0] * old.gain as f32;
                    frame[1] += add[1] * old.gain as f32;
                }
                let keep = old.gain > 0.0 && !finished;
                if !keep { old.voice.change(|control| control.stop = true); }
                keep
            });
            for filter in &mut self.eq { filter.process(out); }
            if let Some(filter) = &mut self.bass { filter.process(out); }
            if let Some(reverb) = &mut self.reverb { reverb.process(out); }
            let step = if self.playing { 1.0 } else { -1.0 } / (0.012 * rate as f32);
            let (left, right) = ((1.0 - self.balance).min(1.0), (1.0 + self.balance).min(1.0));
            for frame in out.chunks_exact_mut(2) {
                self.recent.pop_front();
                self.recent.push_back((frame[0] + frame[1]) * 0.5);
                // Volume and play/pause glide for a few milliseconds: no clicks
                self.ramp = (self.ramp + step).clamp(0.0, 1.0);
                self.level += (self.volume - self.level) * 0.002;
                let gain = self.level * self.preamp * self.ramp;
                frame[0] *= gain * left;
                frame[1] *= gain * right;
            }
        }
        if !self.cues.is_empty() { self.mix_cues(out, frames, latency); }
        soft_limit(out);
    }

    fn mix_cues(&mut self, out: &mut [f32], frames: usize, latency: f64) {
        let start = wall_clock() + latency;
        let end = start + frames as f64 / self.rate;
        let gain = if self.volume == 0.0 { 0.0 } else { (self.volume * 1.5).clamp(0.25, 1.0) } as f64;
        for &(at, accent) in self.cues.iter().filter(|cue| cue.0 < end && cue.0 + CUE_SECONDS >= start) {
            let frequency = if accent { 2640.0 } else { 1760.0 };
            for (index, frame) in out.chunks_exact_mut(2).enumerate() {
                let time = start + index as f64 / self.rate - at;
                if (0.0..CUE_SECONDS).contains(&time) {
                    let value = ((2.0 * std::f64::consts::PI * frequency * time).sin() * (-time / (CUE_SECONDS / 4.0)).exp() * 0.6 * gain) as f32;
                    frame[0] += value;
                    frame[1] += value;
                }
            }
        }
        self.cues.retain(|cue| cue.0 + CUE_SECONDS >= end);
    }
}

fn wall_clock() -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_secs_f64()) }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status { pub position: f64, pub duration: f64, pub playing: bool, pub loading: bool, pub ended: bool, pub error: Option<String> }

pub struct Engine { mixer: Arc<Mutex<Mixer>>, stream: Option<cpal::Stream>, lost: Arc<AtomicBool>, retry: Instant, speed: Speed, spectrum: Spectrum }

impl Engine {
    pub fn new() -> Self {
        let rate = cpal::default_host().default_output_device().and_then(|device| device.default_output_config().ok()).map_or(48000, |config| config.sample_rate());
        Self { mixer: Arc::new(Mutex::new(Mixer::new(rate as f64))), stream: None, lost: Arc::default(), retry: Instant::now(), speed: Speed::default(), spectrum: Spectrum::default() }
    }

    fn open_output(&mut self) -> Result<()> {
        self.stream = None;
        let device = cpal::default_host().default_output_device().context("Nessun dispositivo audio")?;
        let supported = device.default_output_config()?;
        let channels = supported.channels() as usize;
        let mut config: cpal::StreamConfig = supported.into();
        // The mixer keeps its rate for life; Windows converts if another device wants a different one
        config.sample_rate = lock(&self.mixer).rate as u32;
        let (mixer, lost) = (self.mixer.clone(), self.lost.clone());
        lost.store(false, Ordering::Relaxed);
        let mut stereo = Vec::new();
        let stream = device.build_output_stream(config, move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let time = info.timestamp();
            let latency = time.playback.duration_since(time.callback).as_secs_f64();
            if channels == 2 { return lock(&mixer).render(out, latency); }
            stereo.resize(out.len() / channels * 2, 0.0);
            lock(&mixer).render(&mut stereo, latency);
            for (frame, pair) in out.chunks_exact_mut(channels).zip(stereo.chunks_exact(2)) {
                frame.fill(0.0);
                if channels == 1 { frame[0] = (pair[0] + pair[1]) * 0.5; } else { frame[..2].copy_from_slice(pair); }
            }
        }, move |_| lost.store(true, Ordering::Relaxed), None)?;
        stream.play()?;
        self.stream = Some(stream);
        Ok(())
    }

    /// Starts a song, fading out the previous one when `crossfade` > 0. `duration` is a hint until the real one is known.
    pub fn load(&mut self, opener: Opener, at: f64, duration: f64, crossfade: f64, play: bool) -> Result<()> {
        let mut mixer = lock(&self.mixer);
        let voice = Voice::start(opener, at, duration, self.speed, mixer.rate);
        let step = 1.0 / (crossfade.max(0.03) * mixer.rate);
        let old = mixer.current.replace(Playing { voice, gain: if crossfade > 0.0 { 0.0 } else { 1.0 }, fade: (crossfade > 0.0).then_some((step, 1.0)), ended: false });
        if let Some(mut old) = old {
            if mixer.playing && !old.ended { old.fade = Some((-step * old.gain.max(0.01), 0.0)); mixer.leaving.push(old); } else { old.voice.change(|control| control.stop = true); }
        }
        drop(mixer);
        if play { self.play() } else { self.pause(); Ok(()) }
    }
    pub fn play(&mut self) -> Result<()> {
        if self.stream.is_none() || self.lost.load(Ordering::Relaxed) { self.open_output()?; }
        lock(&self.mixer).playing = true;
        Ok(())
    }
    pub fn pause(&mut self) { lock(&self.mixer).playing = false; }
    pub fn unload(&mut self) {
        let mut mixer = lock(&self.mixer);
        let old = mixer.current.take();
        for old in mixer.leaving.drain(..).chain(old) { old.voice.change(|control| control.stop = true); }
        mixer.playing = false;
        drop(mixer);
        self.stream = None;
    }
    fn voice(&self) -> Option<Arc<Voice>> { lock(&self.mixer).current.as_ref().map(|current| current.voice.clone()) }
    pub fn seek(&mut self, seconds: f64) {
        if let Some(current) = &mut lock(&self.mixer).current { current.ended = false; }
        if let Some(voice) = self.voice() { voice.change(|control| { control.position = seconds.max(0.0); control.seek = Some(seconds.max(0.0)); control.finished = false; }); }
    }
    pub fn set_speed(&mut self, rate: f64, keep_pitch: bool) {
        let speed = Speed { rate: rate.clamp(0.5, 2.0), keep_pitch };
        if speed == self.speed { return; }
        self.speed = speed;
        if let Some(voice) = self.voice() { voice.change(|control| { control.speed = speed; control.restart = true; }); }
    }
    pub fn set_loop(&mut self, range: Option<(f64, f64)>) {
        let range = range.filter(|(from, to)| to - from >= 0.05);
        // Restart from the current point: audio past B may already be waiting in the queue
        if let Some(voice) = self.voice() { voice.change(|control| { control.looped = range; control.restart = true; }); }
    }
    pub fn set_volume(&mut self, volume: f32) { lock(&self.mixer).volume = volume.clamp(0.0, 1.0); }
    pub fn set_balance(&mut self, balance: f32) { lock(&self.mixer).balance = balance.clamp(-1.0, 1.0); }
    pub fn set_song_fades(&mut self, enabled: bool) { lock(&self.mixer).song_fades = enabled; }
    pub fn set_equalizer(&mut self, gains: &[f64; 10], preamp_db: f64, enabled: bool) {
        let mut mixer = lock(&self.mixer);
        let mut filters = if enabled { equalizer(gains, mixer.rate) } else { Vec::new() };
        if filters.len() == mixer.eq.len() { for (new, old) in filters.iter_mut().zip(&mixer.eq) { new.keep_state(old); } }
        mixer.eq = filters;
        mixer.preamp = if enabled { 10f32.powf(preamp_db as f32 / 20.0) } else { 1.0 };
    }
    pub fn set_bass(&mut self, amount: f64) {
        let mut mixer = lock(&self.mixer);
        let mut filter = bass_boost(amount, mixer.rate);
        if let (Some(new), Some(old)) = (&mut filter, &mixer.bass) { new.keep_state(old); }
        mixer.bass = filter;
    }
    pub fn set_reverb(&mut self, wet: f64, decay: f64) {
        let rate = {
            let mut mixer = lock(&self.mixer);
            if wet <= 0.001 { mixer.reverb = None; return; }
            if let Some(reverb) = &mut mixer.reverb && (reverb.decay - decay).abs() < 0.01 { reverb.wet = wet as f32; return; }
            mixer.rate
        };
        // Built outside the lock: preparing a long room takes longer than one sound card buffer
        let reverb = Reverb::new(wet as f32, decay, rate);
        lock(&self.mixer).reverb = Some(reverb);
    }
    /// Clicks for "Sincronizza voci", heard at these wall-clock times.
    pub fn schedule_cues(&mut self, cues: impl IntoIterator<Item = (f64, bool)>) -> Result<()> {
        lock(&self.mixer).cues.extend(cues);
        if self.stream.is_none() { self.open_output()?; }
        Ok(())
    }
    pub fn clear_cues(&mut self) { lock(&self.mixer).cues.clear(); }

    /// Called by the UI timer. Also reopens the output when headphones are unplugged.
    pub fn status(&mut self) -> Status {
        if self.lost.load(Ordering::Relaxed) && self.retry.elapsed() > Duration::from_secs(1) {
            self.retry = Instant::now();
            let _ = self.open_output();
        }
        let mixer = lock(&self.mixer);
        let Some(current) = &mixer.current else { return Status::default() };
        let control = lock(&current.voice.control);
        Status { position: control.position, duration: control.duration, playing: mixer.playing,
            loading: control.error.is_none() && (!control.loaded || control.seek.is_some()), ended: current.ended, error: control.error.clone() }
    }
    /// Milliseconds really played since the last call: this is what the stats count.
    pub fn take_heard_ms(&mut self) -> i64 {
        let mut mixer = lock(&self.mixer);
        let milliseconds = (mixer.heard_frames as f64 * 1000.0 / mixer.rate) as i64;
        mixer.heard_frames -= ((milliseconds as f64 * mixer.rate / 1000.0) as u64).min(mixer.heard_frames);
        milliseconds
    }
    pub fn spectrum(&self) -> [f32; BANDS] {
        let (mono, rate, playing) = { let mixer = lock(&self.mixer); (mixer.recent.iter().copied().collect::<Vec<_>>(), mixer.rate, mixer.playing) };
        if playing { self.spectrum.levels(&mono, rate) } else { [0.0; BANDS] }
    }
}
impl Default for Engine { fn default() -> Self { Self::new() } }
impl Drop for Engine { fn drop(&mut self) { self.unload(); } }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::open_file;
    use std::path::{Path, PathBuf};

    /// A 44.1 kHz WAV whose sample value encodes the time, so positions can be checked exactly.
    fn ramp_file(folder: &Path, seconds: f64) -> PathBuf {
        let frames = (seconds * 44100.0) as u32;
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF"); bytes.extend((36 + frames * 4).to_le_bytes()); bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes()); bytes.extend([1, 0, 2, 0]); bytes.extend(44100u32.to_le_bytes());
        bytes.extend(176400u32.to_le_bytes()); bytes.extend([4, 0, 16, 0]); bytes.extend(b"data"); bytes.extend((frames * 4).to_le_bytes());
        for frame in 0..frames { let value = (frame as f64 / 44100.0 * 1000.0) as i16; bytes.extend(value.to_le_bytes()); bytes.extend(value.to_le_bytes()); }
        let path = folder.join("ramp.wav");
        std::fs::write(&path, bytes).unwrap();
        path
    }
    fn engine(path: &Path, at: f64) -> Engine {
        let engine = Engine { mixer: Arc::new(Mutex::new(Mixer::new(48000.0))), stream: None, lost: Arc::default(), retry: Instant::now(), speed: Speed::default(), spectrum: Spectrum::default() };
        put(&engine, path, at);
        engine
    }
    fn put(engine: &Engine, path: &Path, at: f64) {
        let path = path.to_owned();
        let mut mixer = lock(&engine.mixer);
        mixer.song_fades = false; mixer.volume = 1.0; mixer.level = 1.0; mixer.ramp = 1.0; mixer.playing = true;
        mixer.current = Some(Playing { voice: Voice::start(Box::new(move || open_file(&path, None)), at, 0.0, engine.speed, 48000.0), gain: 1.0, fade: None, ended: false });
    }
    /// Plays without a sound card; returns the time encoded in every left sample.
    fn hear(engine: &Engine, seconds: f64) -> Vec<f64> {
        let mut result = Vec::new();
        let mut out = vec![0f32; 960];
        for _ in 0..(seconds * 100.0) as usize {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let ready = { let mixer = lock(&engine.mixer); let current = mixer.current.as_ref().unwrap(); let control = lock(&current.voice.control);
                    control.error.clone().map(|error| panic!("{error}")).unwrap_or(control.seek.is_none() && !control.restart && (control.queued >= 480 || control.finished)) };
                if ready { break; }
                assert!(Instant::now() < deadline, "decoder stuck");
                std::thread::sleep(Duration::from_millis(1));
            }
            lock(&engine.mixer).render(&mut out, 0.0);
            result.extend(out.chunks_exact(2).map(|frame| frame[0] as f64 * 32768.0 / 1000.0));
        }
        result
    }

    #[test]
    fn seeks_exactly_and_reports_the_end() {
        let folder = tempfile::tempdir().unwrap();
        let mut engine = engine(&ramp_file(folder.path(), 10.0), 4.0);
        let heard = hear(&engine, 1.0);
        assert!((heard[24000] - 4.5).abs() < 0.005, "{}", heard[24000]);
        assert!((engine.status().position - 5.0).abs() < 0.01 && (engine.status().duration - 10.0).abs() < 0.01);
        engine.seek(9.5);
        hear(&engine, 0.7);
        assert!(engine.status().ended);
        assert!((engine.take_heard_ms() - 1500).abs() < 15);
        engine.seek(1.0);
        assert!((hear(&engine, 0.1)[2400] - 1.05).abs() < 0.005 && !engine.status().ended);
    }
    #[test]
    fn loops_between_the_points() {
        let folder = tempfile::tempdir().unwrap();
        let mut engine = engine(&ramp_file(folder.path(), 10.0), 2.0);
        engine.set_loop(Some((2.0, 2.5)));
        let heard = hear(&engine, 1.6);
        // The resampler rings for a few samples where 2.5 jumps back to 2.0
        let outside = heard[200..].iter().filter(|time| !(1.99..2.51).contains(*time)).count();
        assert!(outside < 200 && heard[200..].iter().all(|time| (1.9..2.6).contains(time)), "{outside}");
        assert!((heard[24000 + 12000] - 2.25).abs() < 0.01, "{}", heard[36000]);
    }
    #[test]
    fn speed_change_keeps_the_place() {
        let folder = tempfile::tempdir().unwrap();
        for keep_pitch in [true, false] {
            let mut engine = engine(&ramp_file(folder.path(), 10.0), 2.0);
            hear(&engine, 0.5);
            engine.set_speed(1.5, keep_pitch);
            hear(&engine, 1.0);
            let position = engine.status().position;
            assert!((position - 4.0).abs() < 0.08, "{keep_pitch}: {position}");
        }
    }
    #[test]
    fn missing_file_is_an_error() {
        let mut engine = engine(Path::new("nope.mp3"), 0.0);
        for _ in 0..500 { if engine.status().error.is_some() { return; } std::thread::sleep(Duration::from_millis(2)); }
        panic!("no error reported");
    }
}

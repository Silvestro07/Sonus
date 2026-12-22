//! Sound processing, all on interleaved stereo f32. Same EQ, bass boost and reverb recipes as Sonus 1.x.
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex, num_complex::Complex32};
use std::{collections::VecDeque, f64::consts::PI, sync::Arc};

pub const EQ_FREQUENCIES: [f64; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
pub const BASS_MAX_DB: f64 = 12.0;

pub const EQ_PRESETS: &[(&str, [f64; 10])] = &[
    ("Piatto", [0., 0., 0., 0., 0., 0., 0., 0., 0., 0.]),
    ("Bass Boost", [6., 5., 4., 2., 0., 0., 0., 0., 0., 0.]),
    ("Bass Extreme", [10., 8., 6., 3., 0., -1., -1., 0., 0., 0.]),
    ("Bassi + Alti", [6., 5., 3., 0., -1., -1., 0., 3., 5., 6.]),
    ("Alti", [0., 0., 0., 0., 0., 1., 3., 5., 6., 7.]),
    ("Voce", [-2., -2., -1., 1., 3., 4., 4., 3., 1., 0.]),
    ("Rock", [5., 4., 3., 1., -1., -1., 1., 3., 4., 5.]),
    ("Pop", [-1., 0., 2., 3., 4., 3., 1., 0., -1., -1.]),
    ("Hip-Hop", [6., 5., 2., 3., -1., -1., 1., 0., 2., 3.]),
    ("Elettronica", [5., 4., 1., 0., -2., 1., 0., 1., 4., 5.]),
    ("Jazz", [3., 2., 1., 2., -1., -1., 0., 1., 2., 3.]),
    ("Classica", [4., 3., 2., 1., -1., -1., 0., 2., 3., 4.]),
    ("Acustica", [4., 3., 2., 1., 2., 2., 3., 3., 2., 1.]),
    ("Loudness", [5., 4., 1., 0., -1., 0., -1., 1., 4., 5.]),
    ("Notte (bassi soft)", [-4., -3., -2., 0., 1., 2., 2., 1., 0., -1.]),
];

#[derive(Clone, Copy, Debug)]
pub enum Shape { Peak(f64), LowShelf, HighShelf }

#[derive(Clone, Debug)]
pub struct Biquad { b: [f64; 3], a: [f64; 2], state: [[f64; 2]; 2] }

impl Biquad {
    /// RBJ cookbook filters.
    pub fn new(shape: Shape, frequency: f64, gain_db: f64, sample_rate: f64) -> Self {
        let gain = 10f64.powf(gain_db / 40.0);
        // Above Nyquist (8 kHz sources...) the formulas break down
        let omega = 2.0 * PI * frequency.min(sample_rate * 0.45) / sample_rate;
        let (sin, cos) = omega.sin_cos();
        let (b, a) = match shape {
            Shape::Peak(q) => {
                let alpha = sin / (2.0 * q);
                ([1.0 + alpha * gain, -2.0 * cos, 1.0 - alpha * gain], [1.0 + alpha / gain, -2.0 * cos, 1.0 - alpha / gain])
            }
            _ => {
                let root = 2.0 * gain.sqrt() * sin / 2.0 * 2f64.sqrt();
                let (up, down) = (gain + 1.0, gain - 1.0);
                // A high shelf is a low shelf with the cosine mirrored
                let (c, sign) = if matches!(shape, Shape::LowShelf) { (cos, 1.0) } else { (-cos, -1.0) };
                ([gain * (up - down * c + root), sign * 2.0 * gain * (down - up * c), gain * (up - down * c - root)],
                 [up + down * c + root, sign * -2.0 * (down + up * c), up + down * c - root])
            }
        };
        Self { b: b.map(|value| value / a[0]), a: [a[1] / a[0], a[2] / a[0]], state: [[0.0; 2]; 2] }
    }
    pub fn keep_state(&mut self, old: &Biquad) { self.state = old.state; }
    pub fn process(&mut self, samples: &mut [f32]) {
        for frame in samples.chunks_exact_mut(2) {
            for (sample, state) in frame.iter_mut().zip(&mut self.state) {
                let input = *sample as f64;
                let output = self.b[0] * input + state[0];
                state[0] = self.b[1] * input - self.a[0] * output + state[1];
                state[1] = self.b[2] * input - self.a[1] * output;
                *sample = output as f32;
            }
        }
    }
    pub fn gain_db(&self, frequency: f64, sample_rate: f64) -> f64 {
        let omega = 2.0 * PI * frequency / sample_rate;
        let size = |c: [f64; 3]| {
            let re = c[0] + c[1] * omega.cos() + c[2] * (2.0 * omega).cos();
            let im = c[1] * omega.sin() + c[2] * (2.0 * omega).sin();
            re.hypot(im)
        };
        20.0 * (size(self.b) / size([1.0, self.a[0], self.a[1]])).max(1e-9).log10()
    }
}

pub fn equalizer(gains: &[f64; 10], sample_rate: f64) -> Vec<Biquad> {
    gains.iter().enumerate().filter(|(_, gain)| gain.abs() >= 0.05).map(|(index, &gain)| {
        let frequency = EQ_FREQUENCIES[index];
        match index {
            0 => Biquad::new(Shape::LowShelf, frequency * 1.4, gain, sample_rate),
            9 => Biquad::new(Shape::HighShelf, frequency * 0.7, gain, sample_rate),
            _ => Biquad::new(Shape::Peak(1.1), frequency, gain, sample_rate),
        }
    }).collect()
}

impl Biquad {
    /// Loudness change at one frequency, in dB (for the curve on screen)
    pub fn response_db(&self, frequency: f64, sample_rate: f64) -> f64 {
        let angle = 2.0 * std::f64::consts::PI * frequency / sample_rate;
        let sum = |c0: f64, c1: f64, c2: f64| { let (real, imaginary) = (c0 + c1 * angle.cos() + c2 * (2.0 * angle).cos(), c1 * angle.sin() + c2 * (2.0 * angle).sin()); real * real + imaginary * imaginary };
        10.0 * (sum(self.b[0], self.b[1], self.b[2]) / sum(1.0, self.a[0], self.a[1])).max(1e-12).log10()
    }
}
pub fn bass_boost(amount: f64, sample_rate: f64) -> Option<Biquad> {
    (amount > 0.004).then(|| Biquad::new(Shape::LowShelf, 100.0, amount.min(1.0) * BASS_MAX_DB, sample_rate))
}

pub fn soft_limit(samples: &mut [f32]) {
    const LIMIT: f32 = 0.85;
    for sample in samples {
        let size = sample.abs();
        if size > LIMIT { *sample = sample.signum() * (LIMIT + (1.0 - LIMIT) * ((size - LIMIT) / (1.0 - LIMIT)).tanh()); }
    }
}

// ---------- reverb ----------
const BLOCK: usize = 1024;

fn impulse(decay: f64, sample_rate: f64) -> [Vec<f32>; 2] {
    let decay = decay.clamp(0.2, 6.0);
    let length = (sample_rate * decay * 1.1) as usize;
    let delay = (0.018 * sample_rate) as usize;
    let smoothing = 0.35 + (decay / 10.0).min(0.5);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 11) as f64 / (1u64 << 53) as f64 };
    let mut channels = [vec![0f64; delay + length], vec![0f64; delay + length]];
    for (side, channel) in channels.iter_mut().enumerate() {
        let mut last = 0.0;
        for index in 0..length {
            let noise = (-2.0 * random().max(1e-12).ln()).sqrt() * (2.0 * PI * random()).cos();
            let value = noise * (-6.9 * index as f64 / sample_rate / decay).exp();
            last = (1.0 - smoothing) * value + smoothing * last;
            channel[delay + index] = last;
        }
        for (at, gain) in [(0.011, 0.6), (0.019, 0.45), (0.027, 0.35), (0.041, 0.25)] {
            channel[(at * sample_rate) as usize + side * 37] += gain;
        }
    }
    let energy = (channels.iter().flatten().map(|value| value * value).sum::<f64>() / 2.0).sqrt();
    channels.map(|channel| channel.iter().map(|value| (value / energy) as f32).collect())
}

struct ReverbChannel { spectra: Vec<Vec<Complex32>>, history: Vec<Vec<Complex32>>, previous: Vec<f32>, input: Vec<f32>, output: Vec<f32> }

/// Partitioned convolution in fixed blocks, so any sound card buffer size works. The echo arrives one block later.
pub struct Reverb {
    pub wet: f32, pub decay: f64,
    forward: Arc<dyn RealToComplex<f32>>, inverse: Arc<dyn ComplexToReal<f32>>,
    channels: [ReverbChannel; 2], position: usize, filled: usize, time: Vec<f32>, sum: Vec<Complex32>,
}

impl Reverb {
    pub fn new(wet: f32, decay: f64, sample_rate: f64) -> Self {
        let mut planner = RealFftPlanner::new();
        let (forward, inverse) = (planner.plan_fft_forward(BLOCK * 2), planner.plan_fft_inverse(BLOCK * 2));
        let channels = impulse(decay, sample_rate).map(|response| {
            let spectra: Vec<_> = response.chunks(BLOCK).map(|part| {
                let mut time = vec![0.0; BLOCK * 2];
                time[..part.len()].copy_from_slice(part);
                let mut spectrum = forward.make_output_vec();
                forward.process(&mut time, &mut spectrum).expect("fixed fft size");
                spectrum
            }).collect();
            ReverbChannel { history: vec![vec![Complex32::default(); BLOCK + 1]; spectra.len()], spectra,
                previous: vec![0.0; BLOCK], input: vec![0.0; BLOCK], output: vec![0.0; BLOCK] }
        });
        Self { wet, decay, forward, inverse, channels, position: 0, filled: 0, time: vec![0.0; BLOCK * 2], sum: vec![Complex32::default(); BLOCK + 1] }
    }
    pub fn process(&mut self, samples: &mut [f32]) {
        let (dry, wet) = (1.0 - 0.45 * self.wet, 0.6 * self.wet);
        for frame in samples.chunks_exact_mut(2) {
            for (sample, channel) in frame.iter_mut().zip(&mut self.channels) {
                channel.input[self.filled] = *sample;
                *sample = *sample * dry + channel.output[self.filled] * wet;
            }
            self.filled += 1;
            if self.filled == BLOCK { self.filled = 0; self.convolve(); }
        }
    }
    fn convolve(&mut self) {
        let parts = self.channels[0].spectra.len();
        self.position = (self.position + 1) % parts;
        for channel in &mut self.channels {
            self.time[..BLOCK].copy_from_slice(&channel.previous);
            self.time[BLOCK..].copy_from_slice(&channel.input);
            channel.previous.copy_from_slice(&channel.input);
            self.forward.process(&mut self.time, &mut channel.history[self.position]).expect("fixed fft size");
            self.sum.fill(Complex32::default());
            for (part, spectrum) in channel.spectra.iter().enumerate() {
                let past = &channel.history[(self.position + parts - part) % parts];
                for ((sum, a), b) in self.sum.iter_mut().zip(past).zip(spectrum) { *sum += a * b; }
            }
            self.sum[0].im = 0.0;
            self.sum[BLOCK].im = 0.0;
            self.inverse.process(&mut self.sum, &mut self.time).expect("fixed fft size");
            for (output, value) in channel.output.iter_mut().zip(&self.time[BLOCK..]) { *output = value / (BLOCK * 2) as f32; }
        }
    }
}

// ---------- sample rate ----------
const TAPS: usize = 32;
const PHASES: usize = 256;

/// Windowed-sinc resampler. `step` = input frames per output frame (also used for "vinyl" speed changes).
pub struct Resampler { step: f64, table: Vec<f32>, buffer: Vec<f32>, position: f64 }

impl Resampler {
    pub fn new(step: f64) -> Self {
        let cutoff = (1.0 / step).min(1.0) * 0.95;
        let mut table = Vec::with_capacity((PHASES + 1) * TAPS);
        for phase in 0..=PHASES {
            let row: Vec<f64> = (0..TAPS).map(|tap| {
                let x = tap as f64 - (TAPS / 2 - 1) as f64 - phase as f64 / PHASES as f64;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x * cutoff).sin() / (PI * x * cutoff) };
                let w = (x / (TAPS / 2) as f64).clamp(-1.0, 1.0);
                sinc * (0.42 + 0.5 * (PI * w).cos() + 0.08 * (2.0 * PI * w).cos())
            }).collect();
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|value| (value / sum) as f32));
        }
        // Silence in front, so the first real sample sits in the middle of the window
        Self { step, table, buffer: vec![0.0; (TAPS / 2 - 1) * 2], position: 0.0 }
    }
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        self.buffer.extend_from_slice(input);
        let frames = self.buffer.len() / 2;
        while (self.position as usize) + TAPS <= frames {
            let start = self.position as usize;
            let phase = (self.position - start as f64) * PHASES as f64;
            let (row, mix) = (phase as usize, phase.fract() as f32);
            let (first, second) = (&self.table[row * TAPS..][..TAPS], &self.table[(row + 1) * TAPS..][..TAPS]);
            let (mut left, mut right) = (0.0, 0.0);
            for ((frame, a), b) in self.buffer[start * 2..][..TAPS * 2].chunks_exact(2).zip(first).zip(second) {
                let weight = a + (b - a) * mix;
                left += frame[0] * weight;
                right += frame[1] * weight;
            }
            output.extend([left, right]);
            self.position += self.step;
        }
        let used = (self.position as usize).min(frames);
        self.buffer.drain(..used * 2);
        self.position -= used as f64;
    }
}

// ---------- speed without changing the pitch ----------
/// WSOLA: overlapping windows, each one moved to where it matches the previous best.
pub struct Stretch { rate: f64, window: usize, search: usize, input: VecDeque<f32>, target: f64, tail: Vec<f32>, fade: Vec<f32>, scratch: Vec<f32> }

impl Stretch {
    pub fn new(rate: f64, sample_rate: f64) -> Self {
        let hop = (sample_rate * 0.030) as usize;
        let fade = (0..hop).map(|index| (0.5 - 0.5 * (PI * (index as f64 + 0.5) / hop as f64).cos()) as f32).collect();
        Self { rate, window: hop, search: (sample_rate * 0.012) as usize, input: VecDeque::new(), target: 0.0, tail: Vec::new(), fade, scratch: Vec::new() }
    }
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        self.input.extend(input);
        let hop = self.window;
        loop {
            let base = self.target as usize;
            if self.input.len() / 2 < base + 2 * self.search + 2 * hop { break; }
            self.scratch.clear();
            self.scratch.extend(self.input.range(base * 2..(base + 2 * self.search + 2 * hop) * 2));
            let offset = if self.tail.is_empty() { self.search } else { self.best_offset() };
            let part = &self.scratch[offset * 2..][..hop * 4];
            if self.tail.is_empty() { output.extend_from_slice(&part[..hop * 2]); } else {
                for (index, fade) in self.fade.iter().enumerate() {
                    for side in 0..2 {
                        let at = index * 2 + side;
                        output.push(self.tail[at] * (1.0 - fade) + part[at] * fade);
                    }
                }
            }
            self.tail.clear();
            self.tail.extend_from_slice(&part[hop * 2..]);
            self.target += hop as f64 * self.rate;
            let used = self.target as usize;
            if used > 0 && used * 2 <= self.input.len() { self.input.drain(..used * 2); self.target -= used as f64; }
        }
    }
    fn best_offset(&self) -> usize {
        // Coarse then fine: comparing every sample at every offset would be wasteful
        let score = |offset: usize, stride: usize| {
            let (mut dot, mut energy) = (0f32, 1e-6f32);
            let mut index = 0;
            while index < self.window {
                let candidate = self.scratch[(offset + index) * 2] + self.scratch[(offset + index) * 2 + 1];
                dot += (self.tail[index * 2] + self.tail[index * 2 + 1]) * candidate;
                energy += candidate * candidate;
                index += stride;
            }
            dot / energy.sqrt()
        };
        let pick = |range: &mut dyn Iterator<Item = usize>, stride| range.map(|at| (score(at, stride), at))
            .max_by(|a, b| a.0.total_cmp(&b.0)).map_or(self.search, |best| best.1);
        let coarse = pick(&mut (0..=2 * self.search).step_by(8), 8);
        pick(&mut (coarse.saturating_sub(8)..=(coarse + 8).min(2 * self.search)), 4)
    }
}

// ---------- visualizer ----------
pub const BANDS: usize = 32;
pub struct Spectrum { fft: Arc<dyn RealToComplex<f32>>, window: Vec<f32> }
pub const SPECTRUM_SIZE: usize = 2048;

impl Default for Spectrum {
    fn default() -> Self {
        Self { fft: RealFftPlanner::new().plan_fft_forward(SPECTRUM_SIZE),
            window: (0..SPECTRUM_SIZE).map(|index| (0.5 - 0.5 * (2.0 * PI * index as f64 / SPECTRUM_SIZE as f64).cos()) as f32).collect() }
    }
}
impl Spectrum {
    /// `mono` holds the last SPECTRUM_SIZE samples; returns levels 0..1.
    pub fn levels(&self, mono: &[f32], sample_rate: f64) -> [f32; BANDS] {
        let mut time: Vec<f32> = mono.iter().zip(&self.window).map(|(sample, window)| sample * window).collect();
        time.resize(SPECTRUM_SIZE, 0.0);
        let mut bins = self.fft.make_output_vec();
        self.fft.process(&mut time, &mut bins).expect("fixed fft size");
        let bin = |band: usize| (40.0 * 400f64.powf(band as f64 / BANDS as f64) * SPECTRUM_SIZE as f64 / sample_rate) as usize;
        std::array::from_fn(|band| {
            let start = bin(band).min(bins.len() - 1);
            let end = bin(band + 1).clamp(start + 1, bins.len());
            let peak = bins[start..end].iter().map(|value| value.norm()).fold(0.0, f32::max) / (SPECTRUM_SIZE as f32 / 4.0);
            ((20.0 * (peak + 1e-9).log10() + 60.0) / 60.0).clamp(0.0, 1.0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RATE: f64 = 48000.0;

    fn tone(frequency: f64, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|index| [(2.0 * PI * frequency * index as f64 / RATE).sin() as f32 * 0.5; 2]).collect()
    }
    fn frequency(samples: &[f32]) -> f64 {
        let left: Vec<f32> = samples.chunks_exact(2).map(|frame| frame[0]).collect();
        left.windows(2).filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0).count() as f64 / (left.len() as f64 / RATE)
    }

    #[test]
    fn filters_reach_their_gain() {
        assert!((Biquad::new(Shape::Peak(1.1), 1000.0, 6.0, RATE).gain_db(1000.0, RATE) - 6.0).abs() < 0.01);
        assert!((Biquad::new(Shape::LowShelf, 100.0, 12.0, RATE).gain_db(5.0, RATE) - 12.0).abs() < 0.1);
        let high = Biquad::new(Shape::HighShelf, 8000.0, -5.0, RATE);
        assert!((high.gain_db(23000.0, RATE) + 5.0).abs() < 0.2 && high.gain_db(100.0, RATE).abs() < 0.05);
        assert!(equalizer(&[0.0; 10], RATE).is_empty());
    }
    #[test]
    fn stretch_changes_length_not_pitch() {
        for rate in [0.5, 0.8, 1.25, 2.0] {
            let (mut stretch, mut output) = (Stretch::new(rate, RATE), Vec::new());
            for chunk in tone(440.0, 96000).chunks(2000) { stretch.process(chunk, &mut output); }
            let frames = output.len() as f64 / 2.0;
            assert!((frames - 96000.0 / rate).abs() < 6000.0 / rate, "{rate}: {frames}");
            assert!((frequency(&output) - 440.0).abs() < 6.0, "{rate}: {}", frequency(&output));
        }
    }
    #[test]
    fn resampler_keeps_length_and_level() {
        let (mut resampler, mut output) = (Resampler::new(44100.0 / 48000.0), Vec::new());
        for chunk in tone(1000.0, 44100).chunks(1234) { resampler.process(chunk, &mut output); }
        assert!((output.len() as i64 / 2 - 48000).abs() < 40);
        let peak = output[2000..].iter().fold(0f32, |peak, value| peak.max(value.abs()));
        assert!((peak - 0.5).abs() < 0.01, "{peak}");
    }
    #[test]
    fn reverb_rings_after_the_sound_and_fades() {
        let mut reverb = Reverb::new(1.0, 1.0, RATE);
        let mut samples = vec![0f32; 48000 * 4];
        samples[..200].fill(0.8);
        for chunk in samples.chunks_mut(962) { reverb.process(chunk); }
        let energy = |range: std::ops::Range<usize>| samples[range].iter().map(|value| value * value).sum::<f32>();
        assert!(energy(6000..20000) > 1e-3);
        assert!(energy(150000..192000) < energy(6000..20000) / 1000.0);
    }
    #[test]
    fn spectrum_finds_the_tone_and_limiter_holds() {
        let mono: Vec<f32> = tone(1000.0, SPECTRUM_SIZE).chunks_exact(2).map(|frame| frame[0]).collect();
        let levels = Spectrum::default().levels(&mono, RATE);
        let loudest = levels.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert_eq!(loudest, ((1000f64 / 40.0).ln() / 400f64.ln() * BANDS as f64) as usize);
        let mut loud = [3.0, -3.0];
        soft_limit(&mut loud);
        assert!(loud[0] <= 1.0 && loud[1] >= -1.0);
    }
}

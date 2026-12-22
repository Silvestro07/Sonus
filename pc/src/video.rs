//! The song's video, muted, decoded by the graphics card (Media Foundation) and kept in step with the sound.
//! Frames arrive already scaled to the size shown on screen, so nothing bigger than needed is ever copied.
use crate::stream::{Download, Reader};
use anyhow::{Context, Result, bail};
use std::{ffi::c_void, fs::File, io::{Read, Seek, SeekFrom}, path::PathBuf, sync::{Arc, Mutex, MutexGuard, atomic::{AtomicU64, Ordering}, mpsc::{Receiver, RecvTimeoutError, Sender, channel}}, thread::JoinHandle, time::{Duration, Instant}};
use windows::Win32::{Foundation::{E_NOTIMPL, HMODULE, RECT, S_FALSE, S_OK}, Graphics::{Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP}, Direct3D11::*, Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC}}, Media::MediaFoundation::*, System::Com::*};
use windows_core::{BSTR, HRESULT, Interface, Ref, implement};

/// Small differences are fixed by playing the video slightly faster or slower; only real jumps move it.
const HARD_SEEK: f64 = 2.5;
const AUDIO_JUMP: f64 = 1.5;
const DEADBAND: f64 = 0.12;

pub enum Input { File(PathBuf), Stream(Arc<Download>) }
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Audio { pub position: f64, pub rate: f64, pub playing: bool }
/// Opaque RGBA pixels.
#[derive(Default)]
pub struct Frame { pub width: u32, pub height: u32, pub pixels: Vec<u8> }

struct Shared { frame: Mutex<Option<Frame>>, spare: Mutex<Vec<u8>>, audio: Mutex<(Audio, Instant)>, target: Mutex<(u32, u32)>, failed: Mutex<Option<String>>, frames: AtomicU64 }
pub struct Video { shared: Arc<Shared>, stop: Option<Sender<()>>, thread: Option<JoinHandle<()>>, stream: Option<Arc<Download>> }

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|error| error.into_inner()) }

impl Video {
    /// `ready` is called from the video thread for every new frame. `max_fps` 0 = as many as the video has.
    pub fn open(input: Input, audio: Audio, size: (u32, u32), max_fps: u32, ready: impl Fn() + Send + 'static) -> Result<Self> {
        let shared = Arc::new(Shared { frame: Mutex::default(), spare: Mutex::default(), audio: Mutex::new((audio, Instant::now())), target: Mutex::new(size), failed: Mutex::default(), frames: AtomicU64::new(0) });
        let (stop, stopped) = channel();
        let stream = if let Input::Stream(download) = &input { Some(download.clone()) } else { None };
        let inner = shared.clone();
        let thread = std::thread::Builder::new().name("video".into()).spawn(move || {
            if let Err(error) = run(&inner, input, &stopped, max_fps, &ready) { crate::log!("[Video] {error:#}"); *lock(&inner.failed) = Some(format!("{error:#}")); ready(); }
        })?;
        Ok(Self { shared, stop: Some(stop), thread: Some(thread), stream })
    }
    /// Called by the UI timer with where the sound is.
    pub fn follow(&self, audio: Audio) { *lock(&self.shared.audio) = (audio, Instant::now()); }
    /// The size of the area that shows the video, in real pixels.
    pub fn resize(&self, width: u32, height: u32) { *lock(&self.shared.target) = (width.max(2), height.max(2)); }
    pub fn take_frame(&self) -> Option<Frame> { lock(&self.shared.frame).take() }
    /// Gives a used frame's memory back, so a video does not allocate megabytes 30 times a second.
    pub fn recycle(&self, frame: Frame) { *lock(&self.shared.spare) = frame.pixels; }
    pub fn error(&self) -> Option<String> { lock(&self.shared.failed).clone() }
    pub fn frame_count(&self) -> u64 { self.shared.frames.load(Ordering::Relaxed) }
}
impl Drop for Video {
    fn drop(&mut self) {
        self.stop.take();
        // Wakes a reader that waits for bytes, otherwise closing could take long. The thread ends by itself.
        if let Some(stream) = &self.stream { stream.abandon(); }
        drop(self.thread.take());
    }
}

/// A file or a download, as the kind of stream Windows wants.
#[implement(IStream)]
struct MediaStream { media: Mutex<Media>, length: u64 }
enum Media { File(File), Stream(Reader) }

impl ISequentialStream_Impl for MediaStream_Impl {
    fn Read(&self, buffer: *mut c_void, count: u32, done: *mut u32) -> HRESULT {
        // SAFETY: Windows passes a buffer of `count` bytes and an optional counter
        let buffer = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), count as usize) };
        let mut filled = 0;
        let mut media = lock(&self.media);
        while filled < buffer.len() {
            let result = match &mut *media { Media::File(file) => file.read(&mut buffer[filled..]), Media::Stream(reader) => reader.read(&mut buffer[filled..]) };
            match result {
                Ok(0) => break,
                Ok(bytes) => filled += bytes,
                Err(_) if filled > 0 => break,
                Err(_) => return STG_E_READFAULT,
            }
        }
        if !done.is_null() { unsafe { *done = filled as u32 }; }
        if filled < buffer.len() { S_FALSE } else { S_OK }
    }
    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT { E_NOTIMPL }
}
const STG_E_READFAULT: HRESULT = HRESULT(0x8003001Eu32 as i32);

impl IStream_Impl for MediaStream_Impl {
    fn Seek(&self, distance: i64, origin: STREAM_SEEK, position: *mut u64) -> windows_core::Result<()> {
        let to = match origin { STREAM_SEEK_SET => SeekFrom::Start(distance as u64), STREAM_SEEK_CUR => SeekFrom::Current(distance), _ => SeekFrom::Start((self.length as i64 + distance).max(0) as u64) };
        let at = match &mut *lock(&self.media) { Media::File(file) => file.seek(to), Media::Stream(reader) => reader.seek(to) }.map_err(|_| STG_E_READFAULT)?;
        if !position.is_null() { unsafe { *position = at }; }
        Ok(())
    }
    fn Stat(&self, details: *mut STATSTG, _: &STATFLAG) -> windows_core::Result<()> {
        // SAFETY: Windows passes a valid place for the answer
        unsafe { details.write(STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.length, grfMode: STGM_READ, ..Default::default() }) };
        Ok(())
    }
    fn SetSize(&self, _: u64) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    fn Commit(&self, _: &STGC) -> windows_core::Result<()> { Ok(()) }
    fn Revert(&self) -> windows_core::Result<()> { Ok(()) }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows_core::Result<()> { Err(E_NOTIMPL.into()) }
    fn Clone(&self) -> windows_core::Result<IStream> { Err(E_NOTIMPL.into()) }
}

#[implement(IMFMediaEngineNotify)]
struct Events { sender: Mutex<Sender<(u32, usize)>> }
impl IMFMediaEngineNotify_Impl for Events_Impl {
    fn EventNotify(&self, event: u32, detail: usize, _: u32) -> windows_core::Result<()> { let _ = lock(&self.sender).send((event, detail)); Ok(()) }
}

fn run(shared: &Shared, input: Input, stopped: &Receiver<()>, max_fps: u32, ready: &dyn Fn()) -> Result<()> {
    let stream = match input {
        Input::File(path) => { let file = File::open(&path)?; MediaStream { length: file.metadata()?.len(), media: Mutex::new(Media::File(file)) } }
        Input::Stream(download) => {
            let reader = download.reader()?;
            let length = symphonia::core::io::MediaSource::byte_len(&reader).context("video non raggiungibile")?;
            MediaStream { length, media: Mutex::new(Media::Stream(reader)) }
        }
    };
    // SAFETY: plain COM calls on this thread; every object is dropped before CoUninitialize
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let result = MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(Into::into).and_then(|()| { let result = play(shared, stream, stopped, max_fps, ready); let _ = MFShutdown(); result });
        CoUninitialize();
        result
    }
}

unsafe fn play(shared: &Shared, stream: MediaStream, stopped: &Receiver<()>, max_fps: u32, ready: &dyn Fn()) -> Result<()> { unsafe {
    let (mut device, mut context) = (None, None);
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).is_err() {
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
    }
    let (device, context) = (device.context("scheda video")?, context.context("scheda video")?);
    let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    let (mut token, mut manager, mut attributes) = (0, None, None);
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.context("Media Foundation")?;
    manager.ResetDevice(&device, token)?;
    MFCreateAttributes(&mut attributes, 3)?;
    let attributes = attributes.context("Media Foundation")?;
    let (sender, events) = channel();
    let notify: IMFMediaEngineNotify = Events { sender: Mutex::new(sender) }.into();
    attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
    attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
    attributes.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
    let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
    let engine = factory.CreateInstance(MF_MEDIA_ENGINE_FORCEMUTE.0 as u32, &attributes)?;
    let result = follow_audio(shared, stream, stopped, &events, max_fps, ready, &engine, &device, &context);
    let _ = engine.Shutdown();
    result
} }

#[allow(clippy::too_many_arguments)]
unsafe fn follow_audio(shared: &Shared, stream: MediaStream, stopped: &Receiver<()>, events: &Receiver<(u32, usize)>, max_fps: u32, ready: &dyn Fn(),
    engine: &IMFMediaEngine, device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<()> { unsafe {
    let stream: IStream = stream.into();
    let bytes = MFCreateMFByteStreamOnStreamEx(&stream)?;
    bytes.cast::<IMFAttributes>()?.SetString(&MF_BYTESTREAM_CONTENT_TYPE, windows_core::w!("video/mp4"))?;
    engine.SetLoop(true)?;
    engine.cast::<IMFMediaEngineEx>()?.SetSourceFromByteStream(&bytes, &BSTR::from("video.mp4"))?;
    let (mut loaded, mut playing, mut rate, mut moved, mut surfaces) = (false, false, 1.0, Instant::now() - Duration::from_secs(60), None::<Surfaces>);
    let mut last_audio: Option<(f64, Instant)> = None;
    let (mut last_check, mut last_rate, mut last_frame, mut shown) = (Instant::now() - Duration::from_secs(1), Instant::now(), Instant::now() - Duration::from_secs(1), false);
    let started = Instant::now();
    let gap = if max_fps > 0 { Duration::from_secs_f64(0.9 / max_fps as f64) } else { Duration::ZERO };
    loop {
        // Paused videos are looked at rarely, playing ones often enough not to miss a frame
        match stopped.recv_timeout(Duration::from_millis(if playing || !shown { 6 } else { 60 })) { Err(RecvTimeoutError::Timeout) => {} _ => return Ok(()) }
        while let Ok((event, detail)) = events.try_recv() {
            if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 { bail!("il video non si apre (errore {detail}, {:?})", engine.GetError().map(|error| error.GetExtendedErrorCode())); }
            if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32 { loaded = true; }
        }
        if !loaded { if started.elapsed() > Duration::from_secs(30) { bail!("il video non arriva"); } continue; }
        if last_check.elapsed() > Duration::from_millis(100) {
            last_check = Instant::now();
            let (audio, at) = *lock(&shared.audio);
            // An application that stopped telling where the sound is (e.g. frozen) must not run ahead
            let position = audio.position + if audio.playing { at.elapsed().min(Duration::from_secs(1)).as_secs_f64() * audio.rate } else { 0.0 };
            let jumped = last_audio.is_none_or(|(before, when)| (position - before - if playing { when.elapsed().as_secs_f64() * audio.rate } else { 0.0 }).abs() > AUDIO_JUMP);
            last_audio = Some((position, last_check));
            let length = engine.GetDuration();
            let target = if length.is_finite() && length > 0.5 { position % length } else { position };
            let mut offset = engine.GetCurrentTime() - target;
            if length.is_finite() && offset.abs() > length / 2.0 { offset -= length * offset.signum(); }
            let settling = moved.elapsed() < Duration::from_secs(3);
            if jumped && offset.abs() > DEADBAND || !settling && offset.abs() > if audio.playing { HARD_SEEK } else { 0.3 } {
                engine.SetCurrentTime(target)?;
                moved = Instant::now();
                offset = 0.0;
            }
            let step = if audio.playing && offset.abs() > DEADBAND { (1.0 - offset / 3.0).clamp(0.85, 1.15) } else { 1.0 };
            let wanted = audio.rate.clamp(0.25, 4.0) * (step * 50.0_f64).round() / 50.0;
            if (wanted - rate).abs() > 0.001 && (last_rate.elapsed() > Duration::from_millis(700) || step == 1.0) { engine.SetPlaybackRate(wanted)?; rate = wanted; last_rate = Instant::now(); }
            if audio.playing != playing { if audio.playing { engine.Play()?; } else { engine.Pause()?; } playing = audio.playing; }
        }
        // S_FALSE (no new picture) arrives as a time too: the counter tells the difference
        let mut time = 0i64;
        let new = (Interface::vtable(engine).OnVideoStreamTick)(Interface::as_raw(engine), &mut time);
        if new != S_OK || last_frame.elapsed() < gap && shown { continue; }
        let (mut width, mut height) = (0, 0);
        engine.GetNativeVideoSize(Some(&mut width), Some(&mut height))?;
        if width == 0 || height == 0 { continue; }
        let (area_width, area_height) = *lock(&shared.target);
        // Covers the whole area (the UI crops), but never bigger than the video itself
        let scale = (area_width as f64 / width as f64).max(area_height as f64 / height as f64).min(1.0);
        let size = (((width as f64 * scale) as u32).max(16) & !1, ((height as f64 * scale) as u32).max(16) & !1);
        if surfaces.as_ref().is_none_or(|surfaces| surfaces.size != size) { surfaces = Some(Surfaces::new(device, size)?); }
        let Some(surfaces) = &surfaces else { continue };
        engine.TransferVideoFrame(&surfaces.picture, None, &RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 }, None)?;
        context.CopyResource(&surfaces.readable, &surfaces.picture);
        let mut pixels = std::mem::take(&mut *lock(&shared.spare));
        surfaces.read(context, &mut pixels)?;
        *lock(&shared.frame) = Some(Frame { width: size.0, height: size.1, pixels });
        last_frame = Instant::now();
        shown = true;
        shared.frames.fetch_add(1, Ordering::Relaxed);
        ready();
    }
} }

struct Surfaces { size: (u32, u32), picture: ID3D11Texture2D, readable: ID3D11Texture2D }
impl Surfaces {
    unsafe fn new(device: &ID3D11Device, size: (u32, u32)) -> Result<Self> { unsafe {
        let mut details = D3D11_TEXTURE2D_DESC { Width: size.0, Height: size.1, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, CPUAccessFlags: 0, MiscFlags: 0 };
        let (mut picture, mut readable) = (None, None);
        device.CreateTexture2D(&details, None, Some(&mut picture))?;
        details = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..details };
        device.CreateTexture2D(&details, None, Some(&mut readable))?;
        Ok(Self { size, picture: picture.context("texture")?, readable: readable.context("texture")? })
    } }
    unsafe fn read(&self, context: &ID3D11DeviceContext, pixels: &mut Vec<u8>) -> Result<()> { unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&self.readable, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let row = self.size.0 as usize * 4;
        pixels.resize(row * self.size.1 as usize, 0);
        for (line, out) in pixels.chunks_exact_mut(row).enumerate() {
            let source = std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(line * mapped.RowPitch as usize), row);
            for (from, to) in source.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) { *to = [from[2], from[1], from[0], 255]; }
        }
        context.Unmap(&self.readable, 0);
        Ok(())
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(video: &Video, what: &str, seconds: f64, mut done: impl FnMut(&Frame) -> bool) -> Frame {
        let start = Instant::now();
        loop {
            if let Some(error) = video.error() { panic!("{what}: {error}"); }
            if let Some(frame) = video.take_frame() && done(&frame) { return frame; }
            assert!(start.elapsed().as_secs_f64() < seconds, "{what}: no frame");
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    /// clip.mp4: 12 s; the picture gets brighter every second (gray = 20 + second * 18), so a frame tells its time.
    fn second(frame: &Frame) -> f64 {
        let middle = (frame.height / 2 * frame.width + frame.width / 2) as usize * 4;
        (frame.pixels[middle] as f64 - 20.0) / 18.0
    }

    #[test]
    fn shows_the_picture_that_belongs_to_the_sound() {
        let Some(media) = std::env::var_os("SONUS_TEST_MEDIA").map(PathBuf::from) else { eprintln!("SKIPPED: no SONUS_TEST_MEDIA"); return };
        let video = Video::open(Input::File(media.join("clip.mp4")), Audio { position: 5.4, rate: 1.0, playing: false }, (320, 180), 0, || ()).unwrap();
        let frame = wait(&video, "paused in the middle", 5.0, |frame| (second(frame) - 5.0).abs() < 0.3);
        assert_eq!((frame.width, frame.height), (320, 180)); // scaled down from 1280x720
        let begin = Instant::now();
        let before = video.frame_count();
        while begin.elapsed() < Duration::from_millis(2300) { video.follow(Audio { position: 5.4 + begin.elapsed().as_secs_f64(), rate: 1.0, playing: true }); std::thread::sleep(Duration::from_millis(30)); }
        let frame = wait(&video, "playing", 1.0, |_| true);
        assert!((second(&frame) - 7.0).abs() < 0.3, "shows second {}", second(&frame));
        assert!(video.frame_count() - before > 45, "only {} frames", video.frame_count() - before);
        video.follow(Audio { position: 1.5, rate: 1.0, playing: false });
        wait(&video, "jump back", 3.0, |frame| (second(frame) - 1.0).abs() < 0.3);
    }
    #[test]
    fn plays_while_downloading_and_closes_quickly() {
        let Some(media) = std::env::var_os("SONUS_TEST_MEDIA").map(PathBuf::from) else { eprintln!("SKIPPED: no SONUS_TEST_MEDIA"); return };
        let folder = tempfile::tempdir().unwrap();
        let cache = crate::stream::Cache::new(folder.path().into()).unwrap();
        let (address, _) = crate::stream::tests::serve(std::fs::read(media.join("clip.mp4")).unwrap(), true);
        let download = cache.download("video", None, Box::new(move |_| Ok(crate::stream::Link { url: address.clone(), extension: "mp4".into(), ..Default::default() }))).unwrap();
        let video = Video::open(Input::Stream(download), Audio { position: 8.5, rate: 1.0, playing: false }, (640, 360), 0, || ()).unwrap();
        wait(&video, "streamed", 8.0, |frame| (second(frame) - 8.0).abs() < 0.3);
        let start = Instant::now();
        drop(video);
        assert!(start.elapsed() < Duration::from_millis(100));
        let broken = media.join("tone.mp3");
        let video = Video::open(Input::File(broken), Audio::default(), (64, 64), 0, || ()).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(video.take_frame().is_none());
    }
}

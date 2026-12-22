//! Small questions to Windows.
use windows::Win32::{Foundation::POINT, System::{SystemInformation::GetTickCount, Threading::GetCurrentProcessId}, UI::{Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO}, WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, WindowFromPoint}}};

/// Milliseconds since the mouse or the keyboard was last touched, in any program.
pub fn idle_ms() -> u32 {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: the structure is ours and says its own size
    unsafe { if GetLastInputInfo(&mut info).as_bool() { GetTickCount().wrapping_sub(info.dwTime) } else { 0 } }
}
/// Whether the window being used belongs to Sonus.
pub fn in_front() -> bool {
    let mut process = 0;
    // SAFETY: plain questions, nothing is changed
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)); process == GetCurrentProcessId() }
}
/// Whether any part of the window can be seen: five points are enough to notice a game or a browser on top of it.
pub fn can_be_seen(x: i32, y: i32, width: i32, height: i32) -> bool {
    [(1, 1), (1, 5), (5, 1), (5, 5), (3, 3)].into_iter().any(|(across, down)| {
        let mut process = 0;
        // SAFETY: a plain question about what is on screen at that point
        unsafe { GetWindowThreadProcessId(WindowFromPoint(POINT { x: x + width * across / 6, y: y + height * down / 6 }), Some(&mut process)); process == GetCurrentProcessId() }
    })
}

// ---------- one Sonus at a time ----------
/// The name 1.x uses too, so the two versions never open the same library together. Test runs get their own.
fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "utente".into());
    let test = std::env::var("SONUS_DATA_DIR").map(|folder| format!("-{:x}", folder.bytes().fold(5381u64, |sum, byte| sum.wrapping_mul(33) ^ byte as u64))).unwrap_or_default();
    format!(r"\\.\pipe\Sonus-{user}{test}")
}
/// True if another Sonus is open: it gets the message and this one can leave.
pub fn send_to_running(message: &str) -> bool {
    use std::io::Write;
    let answer = std::fs::OpenOptions::new().write(true).open(pipe_name()).and_then(|mut pipe| pipe.write_all(message.as_bytes()));
    answer.is_ok()
}
pub fn listen_for_others(received: impl Fn(String) + Send + 'static) {
    use std::{io::Read, os::windows::io::FromRawHandle};
    use windows::{Win32::{Storage::FileSystem::PIPE_ACCESS_INBOUND, System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT}}, core::HSTRING};
    std::thread::spawn(move || loop {
        // SAFETY: the pipe belongs to this loop; `File` closes it at the end of every turn
        let mut pipe = unsafe {
            let handle = CreateNamedPipeW(&HSTRING::from(pipe_name()), PIPE_ACCESS_INBOUND, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 4, 0, 4096, 0, None);
            if handle.is_invalid() { crate::log!("[App] non posso ascoltare altri avvii"); return; }
            let _ = ConnectNamedPipe(handle, None);
            std::fs::File::from_raw_handle(handle.0)
        };
        let mut text = Vec::new();
        let _ = (&mut pipe).take(4096).read_to_end(&mut text);
        let text = String::from_utf8_lossy(&text).trim().to_owned();
        if !text.is_empty() { received(text); }
    });
}

// ---------- window ----------
/// The program's own group in the taskbar, the same as 1.x.
pub fn set_identity() {
    // SAFETY: a constant text
    unsafe { let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(if std::env::var_os("SONUS_DATA_DIR").is_some() { windows::core::w!("KenHD.SonusTest") } else { windows::core::w!("KenHD.Sonus") }); }
}
/// Title bar in the colour of the interface.
pub fn color_title_bar(window: isize, red: u8, green: u8, blue: u8) {
    use windows::Win32::{Foundation::HWND, Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute}};
    let (dark, color) = (1i32, u32::from_le_bytes([red, green, blue, 0]));
    // SAFETY: both values live until the calls return. Older Windows only refuses the second one
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(window as *mut _), DWMWA_USE_IMMERSIVE_DARK_MODE, &raw const dark as *const _, 4);
        let _ = DwmSetWindowAttribute(HWND(window as *mut _), DWMWA_CAPTION_COLOR, &raw const color as *const _, 4);
    }
}
pub fn copy_text(text: &str) -> windows::core::Result<()> {
    use windows::{ApplicationModel::DataTransfer::{Clipboard, DataPackage}, core::HSTRING};
    let package = DataPackage::new()?;
    package.SetText(&HSTRING::from(text))?;
    Clipboard::SetContent(&package)?;
    Clipboard::Flush()
}

// ---------- media keys, volume overlay, lock screen ----------
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaKey { Play, Pause, Next, Previous }
pub struct MediaSession(windows::Media::SystemMediaTransportControls);
impl MediaSession {
    pub fn new(window: isize, pressed: impl Fn(MediaKey) + Send + Sync + 'static) -> windows::core::Result<Self> {
        use windows::{Foundation::TypedEventHandler, Media::{SystemMediaTransportControls, SystemMediaTransportControlsButton as Button, SystemMediaTransportControlsButtonPressedEventArgs}, Win32::{Foundation::HWND, System::WinRT::ISystemMediaTransportControlsInterop}};
        let interop = windows::core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: the window belongs to this program
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(HWND(window as *mut _))? };
        controls.SetIsEnabled(true)?; controls.SetIsPlayEnabled(true)?; controls.SetIsPauseEnabled(true)?; controls.SetIsStopEnabled(true)?; controls.SetIsNextEnabled(true)?; controls.SetIsPreviousEnabled(true)?;
        controls.ButtonPressed(&TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(move |_, details| {
            if let Some(details) = details.as_ref() {
                let button = details.Button()?;
                if button == Button::Play { pressed(MediaKey::Play); } else if button == Button::Pause || button == Button::Stop { pressed(MediaKey::Pause); } else if button == Button::Next { pressed(MediaKey::Next); } else if button == Button::Previous { pressed(MediaKey::Previous); }
            }
            Ok(())
        }))?;
        Ok(Self(controls))
    }
    pub fn set_playing(&self, playing: Option<bool>) {
        use windows::Media::MediaPlaybackStatus;
        if let Err(error) = self.0.SetPlaybackStatus(match playing { Some(true) => MediaPlaybackStatus::Playing, Some(false) => MediaPlaybackStatus::Paused, None => MediaPlaybackStatus::Stopped }) { crate::log!("[App] stato: {error}"); }
    }
    pub fn set_song(&self, title: &str, artist: &str, album: &str, cover: Option<&[u8]>) -> windows::core::Result<()> {
        use windows::{Media::MediaPlaybackType, Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference}, core::HSTRING};
        let shown = self.0.DisplayUpdater()?;
        shown.ClearAll()?;
        shown.SetType(MediaPlaybackType::Music)?;
        let music = shown.MusicProperties()?;
        music.SetTitle(&HSTRING::from(title))?; music.SetArtist(&HSTRING::from(artist))?; music.SetAlbumTitle(&HSTRING::from(album))?;
        if let Some(cover) = cover {
            let stream = InMemoryRandomAccessStream::new()?;
            let writer = DataWriter::CreateDataWriter(&stream)?;
            writer.WriteBytes(cover)?;
            writer.StoreAsync()?.join()?;
            writer.DetachStream()?;
            stream.Seek(0)?;
            shown.SetThumbnail(&RandomAccessStreamReference::CreateFromStream(&stream)?)?;
        }
        shown.Update()
    }
}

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

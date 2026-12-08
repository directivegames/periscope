//! Keeps a thread on the desktop that has the keyboard and mouse.
//!
//! Windows shows UAC prompts and the lock screen on their own desktop,
//! `Winlogon`. A thread sees the screen, the pointer and its input only on
//! the desktop it is attached to, so the threads that capture, read the
//! pointer or send input call [`follow_input`] now and then, and again when
//! something fails. Only a host running as SYSTEM, as the service starts
//! it, may open that desktop; for anyone else this does nothing.

/// Moves the calling thread to the desktop that has input now, if it is
/// not there already and may go there. Returns whether it moved.
#[cfg(windows)]
pub fn follow_input() -> bool {
    os::follow_input()
}

#[cfg(not(windows))]
pub fn follow_input() -> bool {
    false
}

#[cfg(windows)]
mod os {
    use std::cell::Cell;

    use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetThreadDesktop,
        GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;

    thread_local! {
        /// The desktop this thread opened and moved to, closed when it moves
        /// again. A thread's first desktop is not ours to close.
        static OPENED: Cell<Option<HDESK>> = const { Cell::new(None) };
    }

    pub fn follow_input() -> bool {
        unsafe {
            let Ok(input) = OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0),
            ) else {
                return false;
            };
            let current = GetThreadDesktop(GetCurrentThreadId()).ok();
            let wanted = name(input);
            if wanted.is_none() || current.and_then(name) == wanted {
                let _ = CloseDesktop(input);
                return false;
            }
            if SetThreadDesktop(input).is_err() {
                let _ = CloseDesktop(input);
                return false;
            }
            if let Some(old) = OPENED.replace(Some(input)) {
                let _ = CloseDesktop(old);
            }
            println!(
                "Following input to the {} desktop",
                wanted.unwrap_or_default()
            );
            true
        }
    }

    /// The desktop's name, such as `Default` or `Winlogon`.
    fn name(desktop: HDESK) -> Option<String> {
        let mut buf = [0u16; 128];
        unsafe {
            GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_NAME,
                Some(buf.as_mut_ptr().cast()),
                (buf.len() * 2) as u32,
                None,
            )
            .ok()?;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

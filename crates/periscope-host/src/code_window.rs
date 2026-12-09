//! Shows the pairing code on the host's own screen while a viewer pairs, so
//! the person at the machine can read it out. The code is also printed, but
//! a host that runs as a service has no console, and a console may be
//! hidden behind other windows.
//!
//! The window opens when a viewer asks to pair and closes when pairing ends,
//! either way. On macOS it is a dialog from `osascript`.

/// The window, while it is open. Dropping it closes it.
pub struct CodeWindow {
    #[cfg(windows)]
    shown: windows_impl::Shown,
    #[cfg(target_os = "macos")]
    dialog: Option<std::process::Child>,
}

const TITLE: &str = "Periscope pairing code";

/// What the window says. `version` is the viewer's Periscope version.
fn message(viewer: &str, version: &str, code: &str) -> String {
    format!(
        "{viewer} wants to connect to this computer with Periscope {version}.\n\n\
         Pairing code:  {}  {}\n\n\
         Type it in Periscope on that computer, or read it out to the person there. \
         This window closes when they are done.\n\n\
         If you did not expect this, ignore it: without the code nobody can connect.",
        &code[..3.min(code.len())],
        &code[3.min(code.len())..],
    )
}

impl CodeWindow {
    /// Opens the window. A failure only means the code is not shown on
    /// screen, so it is printed rather than returned.
    pub fn open(viewer: &str, version: &str, code: &str) -> Self {
        let text = message(viewer, version, code);
        #[cfg(windows)]
        {
            CodeWindow {
                shown: windows_impl::show(&text),
            }
        }
        #[cfg(target_os = "macos")]
        {
            // AppleScript strings take backslashes and quotes escaped.
            let quoted = text.replace('\\', "\\\\").replace('"', "\\\"");
            let script = format!(
                "display dialog \"{quoted}\" with title \"{TITLE}\" buttons {{\"OK\"}} default button 1 giving up after 120"
            );
            let dialog = std::process::Command::new("osascript")
                .args(["-e", &script])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|err| eprintln!("could not show the pairing code: {err}"))
                .ok();
            CodeWindow { dialog }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = text;
            CodeWindow {}
        }
    }
}

impl Drop for CodeWindow {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.shown.close();
        #[cfg(target_os = "macos")]
        if let Some(mut dialog) = self.dialog.take() {
            let _ = dialog.kill();
            let _ = dialog.wait();
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
        PostMessageW, WM_CLOSE,
    };
    use windows::core::{HSTRING, w};

    use super::TITLE;

    pub struct Shown {
        /// Set when pairing ends; the window must not open after that.
        done: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    /// Shows a message box on a thread of its own, since it waits for a
    /// click.
    pub fn show(text: &str) -> Shown {
        let done = Arc::new(AtomicBool::new(false));
        let text = HSTRING::from(text);
        let flag = done.clone();
        let thread = std::thread::Builder::new()
            .name("code window".into())
            .spawn(move || {
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                // SAFETY: a plain call with strings that live through it.
                unsafe {
                    MessageBoxW(
                        None,
                        &text,
                        &HSTRING::from(TITLE),
                        MB_OK | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
                    );
                }
            })
            .map_err(|err| eprintln!("could not show the pairing code: {err}"))
            .ok();
        Shown { done, thread }
    }

    impl Shown {
        /// Closes the window. It may not be up yet, so this looks for it a
        /// few times, on a thread of its own so the caller does not wait.
        pub fn close(&mut self) {
            self.done.store(true, Ordering::SeqCst);
            let Some(thread) = self.thread.take() else {
                return;
            };
            let _ = std::thread::Builder::new()
                .name("code window close".into())
                .spawn(move || {
                    for _ in 0..40 {
                        if thread.is_finished() {
                            return;
                        }
                        // SAFETY: plain calls; a stale handle only fails.
                        unsafe {
                            if let Ok(window) = FindWindowW(w!("#32770"), &HSTRING::from(TITLE)) {
                                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_names_the_viewer_and_splits_the_code() {
        let text = message("LAPTOP", "0.3.0", "123456");
        assert!(text.starts_with("LAPTOP wants to connect"));
        assert!(text.contains("123  456"));
    }
}

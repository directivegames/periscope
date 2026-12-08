//! Passes clipboard text between this machine and the other side.
//!
//! The viewer has the same module; both follow `periscope_core::clipboard`.

use std::sync::mpsc;
use std::time::Duration;

use periscope_core::clipboard::ClipboardSync;

/// How often to look for a new copy.
const POLL: Duration = Duration::from_millis(250);

/// Watches the clipboard and calls `send` with text copied here. Text from
/// the other side goes into the returned sender. Dropping it stops the thread.
pub fn spawn(send: impl Fn(String) + Send + 'static) -> mpsc::Sender<String> {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut clipboard = match arboard::Clipboard::new() {
            Ok(clipboard) => clipboard,
            Err(err) => {
                eprintln!("Clipboard sharing is off: {err}");
                return;
            }
        };
        let mut changes = Changes::default();
        changes.changed();
        let mut sync = ClipboardSync::new(clipboard.get_text().ok());
        loop {
            match rx.recv_timeout(POLL) {
                Ok(text) => {
                    if let Some(text) = sync.remote(text) {
                        let chars = text.chars().count();
                        match clipboard.set_text(text) {
                            Ok(()) => println!("Clipboard: got {chars} characters"),
                            Err(err) => eprintln!("could not set the clipboard: {err}"),
                        }
                        changes.changed();
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            if changes.changed()
                && let Ok(text) = clipboard.get_text()
                && let Some(text) = sync.local(text)
            {
                println!("Clipboard: sent {} characters", text.chars().count());
                send(text);
            }
        }
    });
    tx
}

/// Tells whether the clipboard may have changed, without reading it. On
/// Windows reading means opening the clipboard, which other programs then
/// find busy, so Windows' change counter is checked first.
#[derive(Default)]
struct Changes {
    #[cfg(windows)]
    last: u32,
}

impl Changes {
    #[cfg(windows)]
    fn changed(&mut self) -> bool {
        let now = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        std::mem::replace(&mut self.last, now) != now
    }

    #[cfg(not(windows))]
    fn changed(&mut self) -> bool {
        true
    }
}

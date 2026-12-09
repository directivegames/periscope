//! Watches this machine's clipboard, and puts the other side's copies on it.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::sync::mpsc;
use std::time::Duration;

use periscope_core::clipboard::{ClipboardSync, MAX_IMAGE_LEN, MAX_TEXT_LEN, Snapshot};

use crate::Clip;

/// How often to look for a new copy.
const POLL: Duration = Duration::from_millis(250);

/// Watches the clipboard on a thread of its own and calls `send` with what
/// is copied here. What the other side copied goes into the returned
/// sender. Dropping it stops the thread.
pub fn spawn(send: impl Fn(Clip) + Send + 'static) -> mpsc::Sender<Clip> {
    let (tx, rx) = mpsc::channel::<Clip>();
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
        let mut sync = ClipboardSync::new(read(&mut clipboard, false).0);
        loop {
            match rx.recv_timeout(POLL) {
                Ok(clip) => {
                    let what = clip.describe();
                    match put(&mut clipboard, clip) {
                        Ok(()) => println!("Clipboard: got {what}"),
                        Err(err) => eprintln!("could not set the clipboard: {err:#}"),
                    }
                    changes.changed();
                    sync.remote(read(&mut clipboard, false).0);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            if changes.changed() {
                let (snapshot, clip) = read(&mut clipboard, true);
                if sync.local(snapshot)
                    && let Some(clip) = clip
                {
                    println!("Clipboard: sending {}", clip.describe());
                    send(clip);
                }
            }
        }
    });
    tx
}

/// What the clipboard holds, and, if `content`, what to send for it: none
/// when it is too big. Files come first, then text, then an image: an app
/// that copies text often adds a picture of it too.
fn read(clipboard: &mut arboard::Clipboard, content: bool) -> (Snapshot, Option<Clip>) {
    if let Ok(files) = clipboard.get().file_list()
        && !files.is_empty()
    {
        let clip = content.then(|| Clip::Files(files.clone()));
        return (Snapshot::Files(files), clip);
    }
    if let Ok(text) = clipboard.get_text()
        && !text.is_empty()
    {
        let clip = (content && text.len() <= MAX_TEXT_LEN).then(|| Clip::Text(text.clone()));
        return (Snapshot::Text(text), clip);
    }
    if let Ok(image) = clipboard.get_image() {
        let mut hasher = std::hash::DefaultHasher::new();
        (image.width, image.height).hash(&mut hasher);
        image.bytes.hash(&mut hasher);
        let snapshot = Snapshot::Image(hasher.finish());
        let clip = if content {
            match png(&image) {
                Ok(png) if png.len() as u64 <= MAX_IMAGE_LEN => Some(Clip::Image(png)),
                Ok(png) => {
                    eprintln!(
                        "Clipboard: the image is too big to share ({} MB)",
                        png.len() / (1024 * 1024)
                    );
                    None
                }
                Err(err) => {
                    eprintln!("Clipboard: could not read the image: {err:#}");
                    None
                }
            }
        } else {
            None
        };
        return (snapshot, clip);
    }
    (Snapshot::Empty, None)
}

fn png(image: &arboard::ImageData) -> anyhow::Result<Vec<u8>> {
    let rgba = image::RgbaImage::from_raw(
        image.width as u32,
        image.height as u32,
        image.bytes.to_vec(),
    )
    .ok_or_else(|| anyhow::anyhow!("the image has the wrong number of bytes"))?;
    let mut out = Cursor::new(Vec::new());
    rgba.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn put(clipboard: &mut arboard::Clipboard, clip: Clip) -> anyhow::Result<()> {
    match clip {
        Clip::Text(text) => clipboard.set_text(text)?,
        Clip::Image(png) => {
            let rgba =
                image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
            clipboard.set_image(arboard::ImageData {
                width: rgba.width() as usize,
                height: rgba.height() as usize,
                bytes: Cow::Owned(rgba.into_raw()),
            })?
        }
        Clip::Files(paths) => clipboard.set().file_list(&paths)?,
    }
    Ok(())
}

/// Tells whether the clipboard may have changed, without reading it. Reading
/// an image is slow, and on Windows reading means opening the clipboard,
/// which other programs then find busy. Both systems count changes.
#[derive(Default)]
struct Changes {
    last: isize,
}

impl Changes {
    #[cfg(windows)]
    fn changed(&mut self) -> bool {
        // SAFETY: takes no arguments and only reads a counter.
        let now = unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        std::mem::replace(&mut self.last, now as isize) != now as isize
    }

    #[cfg(target_os = "macos")]
    #[allow(unused_unsafe)]
    fn changed(&mut self) -> bool {
        // SAFETY: reads the general pasteboard's change counter.
        let now = unsafe { objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() };
        std::mem::replace(&mut self.last, now) != now
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn changed(&mut self) -> bool {
        true
    }
}

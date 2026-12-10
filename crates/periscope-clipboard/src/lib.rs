//! Shares the clipboard between the host and the viewer: text, images and
//! files. Both ends use it the same way.
//!
//! [`spawn`] watches this machine's clipboard on a thread and hands over
//! what is copied; what the other side copied goes back to it to put on the
//! clipboard. Text travels on the control stream. Images and files travel
//! on a QUIC stream of their own each ([`stream`]), so a big copy does not
//! hold up the mouse and keyboard. Files are sent when they are copied, and
//! the other side keeps them in a folder of its own and puts that copy on
//! its clipboard, ready to paste.
//!
//! The rules both ends follow, such as limits and which paths are safe,
//! are in `periscope_core::clipboard`.

pub mod stream;
mod watch;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use tokio::sync::Semaphore;

pub use watch::spawn;

/// Prints a line. Unlike `println!`, it does not panic when nobody reads
/// the output any more, as when the list that started a session has quit.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// As [`say!`], on the error output.
macro_rules! say_err {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

pub(crate) use {say, say_err};

/// How many copies may arrive at once. More are refused.
const MAX_INCOMING: usize = 2;

/// How long a copy may send nothing before it is given up.
const STALL: Duration = Duration::from_secs(30);

/// What was copied on one side, for the other side's clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    /// A PNG.
    Image(Vec<u8>),
    /// Copied files and folders. Sending reads them from these paths; after
    /// receiving, these are the copies in the receiving folder.
    Files(Vec<PathBuf>),
}

impl Clip {
    /// What it is, for the log.
    pub fn describe(&self) -> String {
        match self {
            Clip::Text(text) => format!("{} characters", text.chars().count()),
            Clip::Image(png) => format!("an image ({} KB)", png.len() / 1024),
            Clip::Files(paths) if paths.len() == 1 => "1 file or folder".into(),
            Clip::Files(paths) => format!("{} files and folders", paths.len()),
        }
    }
}

type Task = tokio::task::JoinHandle<()>;

/// Clipboard sharing for one connection. Dropping it stops it.
pub struct Sharing {
    local: mpsc::Sender<Clip>,
    accept: bool,
    newest: Newest,
    receiving: Task,
    sending: Arc<Mutex<Option<Task>>>,
}

impl Sharing {
    /// Starts watching this clipboard and sharing it over `conn`. Text
    /// copied here goes to `send_text`, for the control stream. Images and
    /// files the other side sends are received into `folder`, unless
    /// `accept` is false (a host that is only viewed). What is in `folder`
    /// is deleted first, but not the folder: it is made if it is missing,
    /// and refused if it is a link. Must run inside the tokio runtime.
    pub fn start(
        conn: quinn::Connection,
        folder: PathBuf,
        accept: bool,
        send_text: impl Fn(String) + Send + 'static,
    ) -> Self {
        let sending: Arc<Mutex<Option<Task>>> = Arc::default();
        let local = watch_local(conn.clone(), sending.clone(), send_text);
        let newest = Newest::default();
        let receiving = tokio::spawn(receive(conn, folder, accept, local.clone(), newest.clone()));
        Self {
            local,
            accept,
            newest,
            receiving,
            sending,
        }
    }

    /// Text the other side copied. It is newer than any image or file copy
    /// still arriving, which then is not put on the clipboard.
    pub fn text_from_peer(&self, text: String) {
        if self.accept {
            let mark = self.newest.next();
            self.newest.deliver(mark, || {
                let _ = self.local.send(Clip::Text(text));
            });
        }
    }
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.receiving.abort();
        if let Ok(mut sending) = self.sending.lock()
            && let Some(task) = sending.take()
        {
            task.abort();
        }
    }
}

/// Watches this clipboard and sends what is copied: text with `send_text`,
/// images and files on a stream of their own. Returns where the other
/// side's copies go.
fn watch_local(
    conn: quinn::Connection,
    sending: Arc<Mutex<Option<Task>>>,
    send_text: impl Fn(String) + Send + 'static,
) -> mpsc::Sender<Clip> {
    let runtime = tokio::runtime::Handle::current();
    // A newer copy of any kind replaces one still on its way, so that the
    // older one cannot land on top of it.
    let replace = move |task: Option<Task>| {
        if let Ok(mut sending) = sending.lock()
            && let Some(old) = std::mem::replace(&mut *sending, task)
        {
            old.abort();
        }
    };
    spawn(move |clip| match clip {
        Clip::Text(text) => {
            replace(None);
            send_text(text);
        }
        clip => {
            let conn = conn.clone();
            let task = runtime.spawn(async move {
                if let Err(err) = stream::send(&conn, clip).await {
                    say_err!("Clipboard: could not send the copy: {err:#}");
                }
            });
            replace(Some(task));
        }
    })
}

/// Receives the other side's images and files into `folder` and hands them
/// to `local`, until the connection ends.
async fn receive(
    conn: quinn::Connection,
    folder: PathBuf,
    accept: bool,
    local: mpsc::Sender<Clip>,
    newest: Newest,
) {
    // Deleting old copies can take a while, so not on the async workers.
    let base = folder.clone();
    let ready = match tokio::task::spawn_blocking(move || stream::prepare(&base)).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            if accept {
                say_err!("Clipboard: images and files from the other side are off: {err:#}");
            }
            false
        }
        Err(err) => {
            say_err!("Clipboard: images and files from the other side are off: {err}");
            false
        }
    };
    let slots = Arc::new(Semaphore::new(MAX_INCOMING));
    while let Ok(mut input) = conn.accept_uni().await {
        if !(accept && ready) {
            let _ = input.stop(0u32.into());
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            say_err!("Clipboard: too many copies are arriving at once; one was refused");
            let _ = input.stop(0u32.into());
            continue;
        };
        let local = local.clone();
        let newest = newest.clone();
        let base = folder.clone();
        let mark = newest.next();
        tokio::spawn(async move {
            let _slot = slot;
            let folder = match tokio::task::spawn_blocking(move || stream::new_folder(&base)).await
            {
                Ok(Ok(folder)) => folder,
                Ok(Err(err)) => {
                    say_err!("Clipboard: could not receive a copy: {err:#}");
                    let _ = input.stop(0u32.into());
                    return;
                }
                Err(err) => {
                    say_err!("Clipboard: could not receive a copy: {err}");
                    let _ = input.stop(0u32.into());
                    return;
                }
            };
            let got = stream::read(&mut stream::Stalled::new(&mut input, STALL), &folder).await;
            let put = match got {
                Ok(clip) => newest.deliver(mark, || {
                    let _ = local.send(clip);
                }),
                Err(err) => {
                    say_err!("Clipboard: could not receive a copy: {err:#}");
                    let _ = input.stop(0u32.into());
                    false
                }
            };
            if !put {
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&folder)).await;
            }
        });
    }
}

/// Which copy from the other side is the newest. Each copy takes a mark as
/// it starts to arrive, and goes on the clipboard only if no copy started
/// after it, so a big copy that finishes late cannot replace a newer one.
#[derive(Clone, Default)]
struct Newest(Arc<Mutex<u64>>);

impl Newest {
    /// The mark of a copy that starts to arrive now.
    fn next(&self) -> u64 {
        let mut newest = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *newest += 1;
        *newest
    }

    /// Runs `put` if the copy marked `mark` is still the newest, and says
    /// whether it did. Holding the lock meanwhile keeps copies in order.
    fn deliver(&self, mark: u64, put: impl FnOnce()) -> bool {
        let newest = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *newest == mark {
            put();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_finish_after_newer_text_are_not_put() {
        let newest = Newest::default();
        let files = newest.next();
        let text = newest.next();
        assert!(newest.deliver(text, || {}));
        assert!(!newest.deliver(files, || {}));
    }

    #[test]
    fn only_the_newest_copy_is_put() {
        let newest = Newest::default();
        let older = newest.next();
        let newer = newest.next();
        let mut put = Vec::new();
        newest.deliver(newer, || put.push(newer));
        newest.deliver(older, || put.push(older));
        assert_eq!(put, [newer]);
    }
}

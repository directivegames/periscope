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

pub use watch::spawn;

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

/// Clipboard sharing for one connection. Dropping it stops it.
pub struct Sharing {
    local: mpsc::Sender<Clip>,
    accept: bool,
    receiving: tokio::task::JoinHandle<()>,
    sending: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl Sharing {
    /// Starts watching this clipboard and sharing it over `conn`. Text
    /// copied here goes to `send_text`, for the control stream. Images and
    /// files the other side sends are received into `folder`, unless
    /// `accept` is false (a host that is only viewed). Must run inside the
    /// tokio runtime.
    pub fn start(
        conn: quinn::Connection,
        folder: PathBuf,
        accept: bool,
        send_text: impl Fn(String) + Send + 'static,
    ) -> Self {
        stream::clear(&folder);
        let runtime = tokio::runtime::Handle::current();
        let sending: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::default();
        let local = {
            let conn = conn.clone();
            let sending = sending.clone();
            spawn(move |clip| match clip {
                Clip::Text(text) => send_text(text),
                clip => {
                    let conn = conn.clone();
                    let task = runtime.spawn(async move {
                        if let Err(err) = stream::send(&conn, clip).await {
                            eprintln!("Clipboard: could not send the copy: {err:#}");
                        }
                    });
                    // A newer copy replaces one still on its way.
                    if let Ok(mut sending) = sending.lock()
                        && let Some(old) = sending.replace(task)
                    {
                        old.abort();
                    }
                }
            })
        };
        let receiving = {
            let local = local.clone();
            tokio::spawn(async move {
                while let Ok(mut input) = conn.accept_uni().await {
                    if !accept {
                        let _ = input.stop(0u32.into());
                        continue;
                    }
                    let local = local.clone();
                    let base = folder.clone();
                    tokio::spawn(async move {
                        let folder = stream::new_folder(&base);
                        match stream::read(&mut input, &folder).await {
                            Ok(clip) => {
                                let _ = local.send(clip);
                            }
                            Err(err) => {
                                eprintln!("Clipboard: could not receive a copy: {err:#}");
                                let _ = tokio::fs::remove_dir_all(&folder).await;
                            }
                        }
                    });
                }
            })
        };
        Self {
            local,
            accept,
            receiving,
            sending,
        }
    }

    /// Text the other side copied.
    pub fn text_from_peer(&self, text: String) {
        if self.accept {
            let _ = self.local.send(Clip::Text(text));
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

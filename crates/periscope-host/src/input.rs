//! Applies the viewer's mouse and keyboard input on this machine.
//!
//! enigo is not `Send` on every platform, so it lives on its own thread and
//! takes events from a channel. Mouse positions are fractions of the screen
//! being sent, which can change during a session, so the thread reads it
//! from `screen` for every move.
//!
//! On macOS input needs Accessibility permission. The system would ask for
//! it each time input starts, which is every time a viewer connects, so the
//! host lets it ask once and keeps a note that it did. The note goes when
//! permission is there, so the host asks again once if an update loses it.
//!
//! macOS tells a process about the permission only when it starts, so a
//! host that found none says so in [`lacks_permission`], and the service's
//! host starts again after the session to see a new one.
//!
//! Moves that queue up while the system is slow are merged into the last
//! one, so the pointer does not lag behind replaying old positions. Keys,
//! buttons and scrolls are never dropped.
//!
//! The thread notes which keys and buttons are down, and lets them all go
//! when the session ends, so a viewer that goes mid-press leaves none stuck.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

#[cfg(not(windows))]
use enigo::Coordinate;
use enigo::{Axis, Button, Direction, Enigo, Keyboard, Mouse, NewConError, Settings};
use periscope_core::keys;
use periscope_core::wire::{InputEvent, MouseButton};

use crate::screens::Rect;

/// Set when input could not start for want of permission.
static LACKS_PERMISSION: AtomicBool = AtomicBool::new(false);

/// Whether input could not start for want of permission, which this process
/// cannot see change.
pub fn lacks_permission() -> bool {
    LACKS_PERMISSION.load(Ordering::Relaxed)
}

/// Events waiting for the input thread at most. Moves are merged, so the
/// queue fills only if the system stops taking input; then new events are
/// dropped, and keys still held are let go when the session ends.
pub const QUEUE: usize = 1024;

/// Starts the input thread. Dropping the sender stops it; send with
/// `try_send`, which never waits. `asked` is the note that says the system
/// has asked for permission to send input.
pub fn spawn(screen: Arc<Mutex<Rect>>, asked: PathBuf) -> mpsc::SyncSender<InputEvent> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    std::thread::spawn(move || {
        if let Err(err) = run(rx, &screen, &asked) {
            eprintln!("input stopped: {err:#}");
        }
    });
    tx
}

/// Starts enigo, letting the system ask for permission only if it has not
/// asked before.
fn start(asked: &Path) -> anyhow::Result<Enigo> {
    let ask = !asked.exists();
    let settings = Settings {
        open_prompt_to_get_permissions: ask,
        ..Settings::default()
    };
    match Enigo::new(&settings) {
        Ok(enigo) => {
            let _ = std::fs::remove_file(asked);
            Ok(enigo)
        }
        Err(NewConError::NoPermission) => {
            LACKS_PERMISSION.store(true, Ordering::Relaxed);
            if ask {
                let _ = std::fs::write(asked, "");
            }
            anyhow::bail!(
                "no permission to send input: allow Periscope in System Settings > Privacy & Security > Accessibility. macOS tells the host only when it starts: the service starts it again after this session, and a host you started needs starting again"
            )
        }
        Err(err) => anyhow::bail!("could not start input injection: {err}"),
    }
}

fn run(rx: mpsc::Receiver<InputEvent>, screen: &Mutex<Rect>, asked: &Path) -> anyhow::Result<()> {
    let mut enigo = start(asked)?;
    let mut scroll = (0.0f32, 0.0f32);
    let mut checked = std::time::Instant::now();
    let mut held = Held::default();

    let mut events = Merged::new(rx);
    while let Some(event) = events.next() {
        held.note(&event);
        // Input goes to the desktop that has input: follow it there.
        if checked.elapsed() >= std::time::Duration::from_millis(100) {
            checked = std::time::Instant::now();
            crate::desktop::follow_input();
        }
        let result = match event {
            InputEvent::MouseMove { x, y } => {
                let (x, y) = screen.lock().unwrap().point(x, y);
                move_mouse(&mut enigo, x, y)
            }
            InputEvent::MouseButton { button, pressed } => {
                enigo.button(enigo_button(button), direction(pressed))
            }
            InputEvent::Scroll { dx, dy } => {
                // Trackpads send fractions of a line; keep the rest for next time.
                scroll.0 += dx;
                scroll.1 += dy;
                let lines = (scroll.0.trunc() as i32, scroll.1.trunc() as i32);
                scroll.0 -= lines.0 as f32;
                scroll.1 -= lines.1 as f32;
                // enigo scrolls down and right for positive lengths.
                let mut result = Ok(());
                if lines.1 != 0 {
                    result = enigo.scroll(-lines.1, Axis::Vertical);
                }
                if lines.0 != 0 && result.is_ok() {
                    result = enigo.scroll(lines.0, Axis::Horizontal);
                }
                result
            }
            InputEvent::Key { usage, pressed } => match keys::lookup(usage) {
                Some(key) => press_key(&mut enigo, key, direction(pressed)),
                None => Ok(()),
            },
        };
        if let Err(err) = result {
            eprintln!("could not apply {event:?}: {err}");
        }
    }
    // The viewer is gone or the session ended.
    let (keys, buttons) = held.take();
    for usage in keys {
        if let Some(key) = keys::lookup(usage) {
            let _ = press_key(&mut enigo, key, Direction::Release);
        }
    }
    for button in buttons {
        let _ = enigo.button(enigo_button(button), Direction::Release);
    }
    Ok(())
}

/// Events from the viewer, with moves that queued up merged into the last.
struct Merged {
    rx: mpsc::Receiver<InputEvent>,
    /// An event taken from the queue while looking past a move.
    next: Option<InputEvent>,
}

impl Merged {
    fn new(rx: mpsc::Receiver<InputEvent>) -> Self {
        Self { rx, next: None }
    }

    /// The next event, waiting for one. `None` once the viewer is gone and
    /// the queue is empty.
    fn next(&mut self) -> Option<InputEvent> {
        let mut event = match self.next.take() {
            Some(event) => event,
            None => self.rx.recv().ok()?,
        };
        while matches!(event, InputEvent::MouseMove { .. }) {
            match self.rx.try_recv() {
                Ok(later @ InputEvent::MouseMove { .. }) => event = later,
                Ok(other) => {
                    self.next = Some(other);
                    break;
                }
                Err(_) => break,
            }
        }
        Some(event)
    }
}

/// The keys and mouse buttons the viewer holds down.
#[derive(Debug, Default)]
struct Held {
    keys: Vec<u16>,
    buttons: Vec<MouseButton>,
}

impl Held {
    fn note(&mut self, event: &InputEvent) {
        match *event {
            InputEvent::Key { usage, pressed } => update(&mut self.keys, usage, pressed),
            InputEvent::MouseButton { button, pressed } => {
                update(&mut self.buttons, button, pressed)
            }
            InputEvent::MouseMove { .. } | InputEvent::Scroll { .. } => {}
        }
    }

    /// What is still down, to let go of.
    fn take(&mut self) -> (Vec<u16>, Vec<MouseButton>) {
        (
            std::mem::take(&mut self.keys),
            std::mem::take(&mut self.buttons),
        )
    }
}

fn update<T: PartialEq>(held: &mut Vec<T>, item: T, pressed: bool) {
    let at = held.iter().position(|h| *h == item);
    match (at, pressed) {
        (None, true) => held.push(item),
        (Some(at), false) => {
            held.swap_remove(at);
        }
        _ => {}
    }
}

fn enigo_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

fn direction(pressed: bool) -> Direction {
    if pressed {
        Direction::Press
    } else {
        Direction::Release
    }
}

/// Moves the pointer to a point on the desktop. enigo's absolute moves on
/// Windows reach only the primary screen, so Windows uses `SendInput` with
/// coordinates across the whole desktop.
#[cfg(windows)]
fn move_mouse(_enigo: &mut Enigo, x: i32, y: i32) -> enigo::InputResult<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    // Absolute moves go from 0 to 65535 across the whole desktop.
    let scale = |v: i32, start: i32, len: i32| {
        ((v - start) as i64 * 65535 / (len - 1).max(1) as i64) as i32
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: scale(x, left, width),
                dy: scale(y, top, height),
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    if sent == 1 {
        Ok(())
    } else {
        Err(enigo::InputError::Simulate("the mouse move was blocked"))
    }
}

/// On macOS enigo's absolute moves take global coordinates, which reach
/// every screen.
#[cfg(not(windows))]
fn move_mouse(enigo: &mut Enigo, x: i32, y: i32) -> enigo::InputResult<()> {
    enigo.move_mouse(x, y, Coordinate::Abs)
}

#[cfg(windows)]
fn press_key(
    enigo: &mut Enigo,
    key: &keys::KeyCodes,
    direction: Direction,
) -> enigo::InputResult<()> {
    enigo.key(enigo::Key::Other(key.windows_vk.into()), direction)
}

#[cfg(target_os = "macos")]
fn press_key(
    enigo: &mut Enigo,
    key: &keys::KeyCodes,
    direction: Direction,
) -> enigo::InputResult<()> {
    match key.mac_keycode {
        Some(code) => enigo.raw(code, direction),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(usage: u16, pressed: bool) -> InputEvent {
        InputEvent::Key { usage, pressed }
    }

    fn mouse(x: f32) -> InputEvent {
        InputEvent::MouseMove { x, y: 0.5 }
    }

    #[test]
    fn queued_moves_merge_into_the_last_and_keys_stay_in_order() {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        for event in [
            mouse(0.1),
            mouse(0.2),
            mouse(0.3),
            key(4, true),
            mouse(0.4),
            key(4, false),
            mouse(0.5),
            mouse(0.6),
        ] {
            tx.send(event).unwrap();
        }
        drop(tx);
        let mut merged = Merged::new(rx);
        let got: Vec<_> = std::iter::from_fn(|| merged.next()).collect();
        assert_eq!(
            got,
            [
                mouse(0.3),
                key(4, true),
                mouse(0.4),
                key(4, false),
                mouse(0.6)
            ]
        );
    }

    #[test]
    fn keys_and_buttons_still_down_are_let_go() {
        let mut held = Held::default();
        held.note(&key(4, true));
        held.note(&key(5, true));
        held.note(&key(4, false));
        held.note(&InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        });
        held.note(&InputEvent::MouseMove { x: 0.5, y: 0.5 });
        assert_eq!(held.take(), (vec![5], vec![MouseButton::Left]));
        assert_eq!(held.take(), (vec![], vec![]), "each is let go once");
    }

    #[test]
    fn a_key_repeat_is_held_once() {
        let mut held = Held::default();
        held.note(&key(4, true));
        held.note(&key(4, true));
        held.note(&key(4, false));
        assert_eq!(held.take(), (vec![], vec![]));
    }
}

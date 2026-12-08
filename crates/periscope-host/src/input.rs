//! Applies the viewer's mouse and keyboard input on this machine.
//!
//! enigo is not `Send` on every platform, so it lives on its own thread and
//! takes events from a channel.

use std::sync::mpsc;

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use periscope_core::keys;
use periscope_core::wire::{InputEvent, MouseButton};

/// Starts the input thread. Dropping the sender stops it.
pub fn spawn() -> mpsc::Sender<InputEvent> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Err(err) = run(rx) {
            eprintln!("input stopped: {err:#}");
        }
    });
    tx
}

fn run(rx: mpsc::Receiver<InputEvent>) -> anyhow::Result<()> {
    let mut enigo = Enigo::new(&Settings::default())
        .map_err(|err| anyhow::anyhow!("could not start input injection: {err}"))?;
    // The size of the main display in the coordinates enigo moves the mouse in:
    // physical pixels on Windows, points on macOS.
    let (width, height) = enigo
        .main_display()
        .map_err(|err| anyhow::anyhow!("could not get the display size: {err}"))?;
    let mut scroll = (0.0f32, 0.0f32);

    for event in rx {
        let result = match event {
            InputEvent::MouseMove { x, y } => {
                let x = (x.clamp(0.0, 1.0) * (width - 1) as f32).round() as i32;
                let y = (y.clamp(0.0, 1.0) * (height - 1) as f32).round() as i32;
                enigo.move_mouse(x, y, Coordinate::Abs)
            }
            InputEvent::MouseButton { button, pressed } => enigo.button(
                match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                },
                direction(pressed),
            ),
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
    Ok(())
}

fn direction(pressed: bool) -> Direction {
    if pressed {
        Direction::Press
    } else {
        Direction::Release
    }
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

//! Watches the host's pointer and tells the viewer what it looks like and
//! where it is. The screen capture does not include the pointer; the viewer
//! draws it, which keeps it smooth even when video lags.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use periscope_core::wire::ControlMessage;
use tokio::sync::mpsc::UnboundedSender;

use crate::screens::Rect;

/// How often to look at the pointer: about twice per frame at 60 fps.
const POLL: Duration = Duration::from_millis(8);

/// Watches the pointer until `stop` is set or the viewer is gone.
pub fn spawn(
    screen: Arc<Mutex<Rect>>,
    out: UnboundedSender<ControlMessage>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut shape = None;
        let mut sent = None;
        let mut checked = std::time::Instant::now();
        while !stop.load(Ordering::Relaxed) {
            // The pointer belongs to the desktop that has input.
            if checked.elapsed() >= std::time::Duration::from_millis(250) {
                checked = std::time::Instant::now();
                if crate::desktop::follow_input() {
                    shape = None;
                }
            }
            if let Some(pointer) = os::read() {
                if pointer.showing && shape != Some(pointer.handle) {
                    shape = Some(pointer.handle);
                    if let Some(image) = os::shape(pointer.handle)
                        && out.send(ControlMessage::CursorShape(image)).is_err()
                    {
                        return;
                    }
                }
                let rect = *screen.lock().unwrap();
                let at = rect.fraction(pointer.x, pointer.y);
                let position = match at {
                    Some((x, y)) if pointer.showing => (x, y, true),
                    _ => (0.0, 0.0, false),
                };
                if sent != Some(position) {
                    sent = Some(position);
                    let (x, y, visible) = position;
                    let message = ControlMessage::CursorPosition { x, y, visible };
                    if out.send(message).is_err() {
                        return;
                    }
                }
            }
            std::thread::sleep(POLL);
        }
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
struct Pointer {
    /// Changes when the pointer's image does.
    handle: isize,
    /// Desktop coordinates, as in [`Rect`].
    x: i32,
    y: i32,
    showing: bool,
}

/// Splits a black-and-white pointer's mask, the AND mask above the XOR
/// mask, into the two and the pointer's height. `None` for a shape that is
/// too big or whose mask is short.
#[cfg_attr(not(windows), allow(dead_code))]
fn split_masks(
    pixels: &[bool],
    width: usize,
    mask_height: usize,
) -> Option<(&[bool], &[bool], usize)> {
    let height = mask_height / 2;
    if !periscope_core::cursor::fits(width, height) || pixels.len() < 2 * width * height {
        return None;
    }
    let (and, xor) = pixels.split_at(width * height);
    Some((and, &xor[..width * height], height))
}

#[cfg(windows)]
mod os {
    use periscope_core::cursor;
    use periscope_core::wire::CursorImage;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HICON, ICONINFO,
    };

    use super::Pointer;

    pub fn read() -> Option<Pointer> {
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetCursorInfo(&mut info) }.ok()?;
        Some(Pointer {
            handle: info.hCursor.0 as isize,
            x: info.ptScreenPos.x,
            y: info.ptScreenPos.y,
            showing: info.flags.0 & CURSOR_SHOWING.0 != 0,
        })
    }

    /// The pointer's image, from its GDI bitmaps.
    pub fn shape(handle: isize) -> Option<CursorImage> {
        let mut icon = ICONINFO::default();
        unsafe { GetIconInfo(HICON(handle as *mut _), &mut icon) }.ok()?;
        let image = read_icon(&icon);
        unsafe {
            if !icon.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(icon.hbmColor.0));
            }
            let _ = DeleteObject(HGDIOBJ(icon.hbmMask.0));
        }
        if image.is_none() {
            eprintln!("could not read the pointer's image");
        }
        image
    }

    fn read_icon(icon: &ICONINFO) -> Option<CursorImage> {
        let (mask, width, mask_height) = bits(icon.hbmMask)?;
        let set = |pixel: &[u8; 4]| pixel[0] != 0;
        let pixels: Vec<bool> = mask.as_chunks::<4>().0.iter().map(set).collect();
        let (rgba, height) = if icon.hbmColor.is_invalid() {
            // Black and white: the AND mask on top of the XOR mask.
            let (and, xor, height) = super::split_masks(&pixels, width, mask_height)?;
            (cursor::from_masks(and, xor, width, height), height)
        } else {
            let (color, color_width, height) = bits(icon.hbmColor)?;
            // The mask must cover every colour pixel.
            if color_width != width || !cursor::fits(width, height) || pixels.len() < width * height
            {
                return None;
            }
            (cursor::from_bgra(&color, &pixels), height)
        };
        Some(CursorImage {
            width: width as u16,
            height: height as u16,
            hot_x: (icon.xHotspot as u16).min(width as u16 - 1),
            hot_y: (icon.yHotspot as u16).min(height as u16 - 1),
            rgba,
        })
    }

    /// A bitmap's pixels as 32-bit BGRA, top row first, with its size.
    fn bits(bitmap: HBITMAP) -> Option<(Vec<u8>, usize, usize)> {
        let mut bm = BITMAP::default();
        let got = unsafe {
            GetObjectW(
                HGDIOBJ(bitmap.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bm as *mut BITMAP).cast()),
            )
        };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let (width, height) = (bm.bmWidth as usize, bm.bmHeight as usize);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bm.bmWidth,
                // Negative: top row first.
                biHeight: -bm.bmHeight,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; width * height * 4];
        let lines = unsafe {
            let dc = GetDC(None);
            let lines = GetDIBits(
                dc,
                bitmap,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            lines
        };
        (lines > 0).then_some((pixels, width, height))
    }
}

/// Other systems do not report the pointer yet; the viewer shows its own.
#[cfg(not(windows))]
mod os {
    use periscope_core::wire::CursorImage;

    use super::Pointer;

    pub fn read() -> Option<Pointer> {
        None
    }

    pub fn shape(_handle: isize) -> Option<CursorImage> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_black_and_white_pointer_is_skipped() {
        let pixels = vec![false; 4 * 6];
        let (and, xor, height) = split_masks(&pixels, 4, 6).unwrap();
        assert_eq!((and.len(), xor.len(), height), (12, 12, 3));
        // A mask too short for its size, one too small, one too big.
        assert!(split_masks(&pixels[..20], 4, 6).is_none());
        assert!(split_masks(&pixels, 4, 1).is_none());
        assert!(split_masks(&vec![false; 1000 * 2], 1000, 2).is_none());
    }
}

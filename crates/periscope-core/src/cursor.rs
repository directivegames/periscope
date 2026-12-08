//! Pointer images: turning the OS's forms into RGBA, and drawing one onto
//! a frame.

use crate::wire::{CursorImage, MAX_CURSOR_SIZE};

/// Builds an image from a black-and-white cursor's two masks, as Windows
/// keeps them. Per pixel: AND 0 and XOR 0 is black, AND 0 and XOR 1 white,
/// AND 1 and XOR 0 see-through, and AND 1 and XOR 1 inverts the screen.
///
/// RGBA cannot invert, so inverting pixels become black with a white edge
/// around them, which shows on light and dark backgrounds alike. The text
/// cursor (I-beam) is drawn that way.
pub fn from_masks(and: &[bool], xor: &[bool], width: usize, height: usize) -> Vec<u8> {
    let at = |x: usize, y: usize| (and[y * width + x], xor[y * width + x]);
    let inverts = |x: isize, y: isize| {
        x >= 0
            && y >= 0
            && (x as usize) < width
            && (y as usize) < height
            && at(x as usize, y as usize) == (true, true)
    };
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let pixel = match at(x, y) {
                (false, false) | (true, true) => [0, 0, 0, 255],
                (false, true) => [255, 255, 255, 255],
                (true, false) => {
                    let (x, y) = (x as isize, y as isize);
                    let edge = (-1..=1)
                        .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
                        .any(|(dx, dy)| inverts(x + dx, y + dy));
                    if edge {
                        [255, 255, 255, 255]
                    } else {
                        [0, 0, 0, 0]
                    }
                }
            };
            rgba.extend_from_slice(&pixel);
        }
    }
    rgba
}

/// Builds an image from a colour cursor given as BGRA. If the colour has
/// no alpha at all, the cursor is an old kind whose see-through pixels are
/// the ones set in `mask`.
pub fn from_bgra(bgra: &[u8], mask: &[bool]) -> Vec<u8> {
    let pixels = bgra.as_chunks::<4>().0;
    let has_alpha = pixels.iter().any(|p| p[3] != 0);
    pixels
        .iter()
        .zip(mask)
        .flat_map(|(p, &clear)| {
            let alpha = if has_alpha {
                p[3]
            } else if clear {
                0
            } else {
                255
            };
            [p[2], p[1], p[0], alpha]
        })
        .collect()
}

/// Whether an image of this size can be sent.
pub fn fits(width: usize, height: usize) -> bool {
    width > 0
        && height > 0
        && width <= MAX_CURSOR_SIZE as usize
        && height <= MAX_CURSOR_SIZE as usize
}

/// Draws `cursor` onto an RGBA frame with its hot spot at pixel (`x`, `y`).
pub fn draw(
    frame: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    cursor: &CursorImage,
    x: i32,
    y: i32,
) {
    let left = x - cursor.hot_x as i32;
    let top = y - cursor.hot_y as i32;
    for cy in 0..cursor.height as i32 {
        let fy = top + cy;
        if fy < 0 || fy >= frame_height as i32 {
            continue;
        }
        for cx in 0..cursor.width as i32 {
            let fx = left + cx;
            if fx < 0 || fx >= frame_width as i32 {
                continue;
            }
            let src = &cursor.rgba[((cy * cursor.width as i32 + cx) * 4) as usize..][..4];
            let dst = &mut frame[((fy * frame_width as i32 + fx) * 4) as usize..][..4];
            let alpha = src[3] as u32;
            for i in 0..3 {
                dst[i] =
                    ((src[i] as u32 * alpha + dst[i] as u32 * (255 - alpha) + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_give_black_white_and_see_through() {
        let and = [false, false, true];
        let xor = [false, true, false];
        let rgba = from_masks(&and, &xor, 3, 1);
        assert_eq!(rgba, [0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn inverting_pixels_get_a_white_edge() {
        // A 3x1 cursor whose middle pixel inverts.
        let and = [true, true, true];
        let xor = [false, true, false];
        let rgba = from_masks(&and, &xor, 3, 1);
        assert_eq!(&rgba[4..8], [0, 0, 0, 255]);
        assert_eq!(&rgba[0..4], [255, 255, 255, 255]);
        assert_eq!(&rgba[8..12], [255, 255, 255, 255]);
    }

    #[test]
    fn colour_without_alpha_takes_it_from_the_mask() {
        let bgra = [10, 20, 30, 0, 40, 50, 60, 0];
        assert_eq!(
            from_bgra(&bgra, &[false, true]),
            [30, 20, 10, 255, 60, 50, 40, 0]
        );
        let with_alpha = [10, 20, 30, 128, 0, 0, 0, 0];
        assert_eq!(
            from_bgra(&with_alpha, &[true, true]),
            [30, 20, 10, 128, 0, 0, 0, 0]
        );
    }

    #[test]
    fn drawing_puts_the_hot_spot_on_the_point_and_clips_at_edges() {
        let cursor = CursorImage {
            width: 2,
            height: 1,
            hot_x: 1,
            hot_y: 0,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        };
        let mut frame = vec![0u8; 3 * 4];
        draw(&mut frame, 3, 1, &cursor, 0, 0);
        // The red pixel is off the left edge; the green one is at (0, 0).
        assert_eq!(&frame[0..4], [0, 255, 0, 0]);
        assert_eq!(&frame[4..8], [0, 0, 0, 0]);
    }
}

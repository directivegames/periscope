//! Shrinks frames before encoding.
//!
//! Software H.264 cannot keep up with a 4K screen, so the host may encode a
//! smaller copy. The viewer sends mouse positions as fractions of the screen,
//! so input still lands in the right place.

/// The size to encode a `width` by `height` screen at: no wider than
/// `max_width` (if given), the same shape, and even on both sides, which
/// H.264 with half-size chroma needs. The GPU scales to any size, so this
/// need not be a whole fraction of the screen.
pub fn fit_width(width: u32, height: u32, max_width: Option<u32>) -> (u32, u32) {
    let (w, h) = match max_width {
        Some(max) if width > max && max > 0 => {
            let h = (height as u64 * max as u64 + width as u64 / 2) / width as u64;
            (max, h as u32)
        }
        _ => (width, height),
    };
    ((w & !1).max(2), (h & !1).max(2))
}

/// Video is not made narrower than this for a small window, so a window
/// made larger again looks sharp at once, before the host catches up.
pub const MIN_WINDOW_WIDTH: u32 = 640;

/// The width to send a `screen` at for a viewer window of `window` pixels:
/// wide enough to fill the window where the picture fits it, rounded up to
/// a whole macroblock. `None` means the full width: the window is as large
/// as the screen, or its size is not known.
pub fn width_for_window(screen: (u32, u32), window: (u32, u32)) -> Option<u32> {
    let ((sw, sh), (ww, wh)) = (screen, window);
    if sw == 0 || sh == 0 || ww == 0 || wh == 0 {
        return None;
    }
    // The picture keeps its shape, so the window's height may be the limit.
    let by_height = (wh as u64 * sw as u64).div_ceil(sh as u64);
    let width = (ww as u64).min(by_height).max(MIN_WINDOW_WIDTH as u64);
    let width = width.div_ceil(16) * 16;
    (width < sw as u64).then_some(width as u32)
}

/// The smaller of two width limits, where `None` means no limit.
pub fn narrowest(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (limit, None) | (None, limit) => limit,
    }
}

/// The most 16 by 16 macroblocks in a frame that H.264 allows, at level
/// 5.2: 4096 by 2304 pixels.
pub const H264_MAX_MACROBLOCKS: u32 = 36_864;

/// The widest frame hardware H.264 encoders take.
pub const H264_MAX_WIDTH: u32 = 4096;

/// Like [`fit_width`], and also small enough for H.264, which a 5K screen
/// is not: such a screen is shrunk until it fits.
pub fn fit_h264(width: u32, height: u32, max_width: Option<u32>) -> (u32, u32) {
    let mut limit = max_width.unwrap_or(width).min(width).min(H264_MAX_WIDTH);
    loop {
        let (w, h) = fit_width(width, height, Some(limit));
        if w.div_ceil(16) * h.div_ceil(16) <= H264_MAX_MACROBLOCKS || limit <= 16 {
            return (w, h);
        }
        limit -= 16;
    }
}

/// The whole-number factor that brings `width` down to `max_width` or less.
pub fn factor_for(width: u32, max_width: u32) -> u32 {
    width.div_ceil(max_width.max(1)).max(1)
}

/// Averages each `factor` by `factor` block of pixels into one. Pixels past
/// the last whole block on the right and bottom are dropped.
pub fn downscale_rgba(src: &[u8], width: u32, height: u32, factor: u32) -> (Vec<u8>, u32, u32) {
    let (w, h, f) = (width as usize, height as usize, factor.max(1) as usize);
    let (ow, oh) = (w / f, h / f);
    let mut out = vec![0u8; ow * oh * 4];
    let mut sums = vec![0u32; ow * 4];
    let area = (f * f) as u32;
    for oy in 0..oh {
        sums.fill(0);
        for row in src[oy * f * w * 4..(oy * f + f) * w * 4].chunks_exact(w * 4) {
            for (ox, block) in row[..ow * f * 4].chunks_exact(f * 4).enumerate() {
                for pixel in block.as_chunks::<4>().0 {
                    for (sum, &value) in sums[ox * 4..ox * 4 + 4].iter_mut().zip(pixel) {
                        *sum += value as u32;
                    }
                }
            }
        }
        let out_row = &mut out[oy * ow * 4..(oy + 1) * ow * 4];
        for (o, s) in out_row.iter_mut().zip(&sums) {
            *o = ((s + area / 2) / area) as u8;
        }
    }
    (out, ow as u32, oh as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_as_large_as_the_screen_gets_the_full_width() {
        assert_eq!(width_for_window((3840, 2160), (3840, 2160)), None);
        assert_eq!(width_for_window((3840, 2160), (5120, 2880)), None);
        assert_eq!(width_for_window((3840, 2160), (0, 0)), None);
    }

    #[test]
    fn a_smaller_window_gets_video_that_fills_it() {
        // Wide window: the height is the limit.
        assert_eq!(width_for_window((3840, 2160), (2824, 1300)), Some(2320));
        // Tall window: the width is the limit.
        assert_eq!(width_for_window((3840, 2160), (1900, 2000)), Some(1904));
    }

    #[test]
    fn a_tiny_window_still_gets_a_usable_width() {
        assert_eq!(width_for_window((3840, 2160), (200, 100)), Some(640));
    }

    #[test]
    fn fit_h264_keeps_a_retina_screen_whole_and_shrinks_a_5k_one() {
        assert_eq!(fit_h264(2992, 1934, None), (2992, 1934));
        assert_eq!(fit_h264(2992, 1934, Some(1920)), (1920, 1240));
        assert_eq!(fit_h264(3840, 2160, None), (3840, 2160));
        let (w, h) = fit_h264(5120, 2880, None);
        assert!(w <= H264_MAX_WIDTH);
        assert!(w.div_ceil(16) * h.div_ceil(16) <= H264_MAX_MACROBLOCKS);
        assert!(w >= 4000, "shrinks no more than it must: {w}x{h}");
        let (w, h) = fit_h264(6016, 3384, None);
        assert!(w.div_ceil(16) * h.div_ceil(16) <= H264_MAX_MACROBLOCKS);
    }

    #[test]
    fn fit_width_keeps_the_shape_and_even_sides() {
        assert_eq!(fit_width(3840, 2160, None), (3840, 2160));
        assert_eq!(fit_width(3840, 2160, Some(1920)), (1920, 1080));
        assert_eq!(fit_width(2560, 1600, Some(1920)), (1920, 1200));
        assert_eq!(fit_width(1366, 768, Some(1920)), (1366, 768));
        assert_eq!(fit_width(1025, 767, None), (1024, 766));
        assert_eq!(fit_width(3000, 2001, Some(1001)), (1000, 668));
    }

    #[test]
    fn factor_brings_the_width_within_the_limit() {
        assert_eq!(factor_for(3840, 1920), 2);
        assert_eq!(factor_for(2560, 1920), 2);
        assert_eq!(factor_for(1920, 1920), 1);
        assert_eq!(factor_for(1280, 1920), 1);
        assert_eq!(factor_for(5120, 1920), 3);
    }

    #[test]
    fn each_block_becomes_its_average() {
        // 4x2 pixels: a black-and-white block, then a solid red block.
        let black = [0, 0, 0, 255];
        let white = [255, 255, 255, 255];
        let red = [200, 0, 0, 255];
        let rows = [[black, white, red, red], [white, black, red, red]];
        let src: Vec<u8> = rows.iter().flatten().flatten().copied().collect();
        let (out, w, h) = downscale_rgba(&src, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out, [128, 128, 128, 255, 200, 0, 0, 255]);
    }

    #[test]
    fn a_factor_of_one_copies_the_frame() {
        let src: Vec<u8> = (0..3 * 2 * 4).map(|i| i as u8).collect();
        let (out, w, h) = downscale_rgba(&src, 3, 2, 1);
        assert_eq!((out, w, h), (src, 3, 2));
    }
}

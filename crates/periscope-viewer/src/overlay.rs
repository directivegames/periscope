//! The stats overlay's image: rows of text drawn on the CPU, which the
//! window draws over the picture. It changes once a second and is small,
//! so drawing it here costs nothing next to the video.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};

const FONT: &[u8] = include_bytes!("../../../assets/fonts/FiraMono-Medium.ttf");

/// In logical pixels.
const TEXT_SIZE: f32 = 13.0;
const PADDING: f32 = 10.0;
const CORNER: f32 = 6.0;
/// Straight alpha, as the window blends it.
const BACKGROUND: [u8; 4] = [20, 20, 20, 215];
const LABEL: [u8; 3] = [165, 165, 165];
const VALUE: [u8; 3] = [240, 240, 240];
/// Longer values, such as a decoder's full name, are cut short.
const MAX_VALUE_CHARS: usize = 48;

/// An RGBA image with straight alpha.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Draws `rows` as two columns, labels and then values, on a dark box with
/// round corners. `scale` is the window's scale factor.
pub fn render(rows: &[(&str, String)], scale: f32) -> Image {
    let rows: Vec<(&str, String)> = rows.iter().map(|(l, v)| (*l, shorten(v))).collect();
    let font = FontRef::try_from_slice(FONT).expect("the overlay font is a font");
    let size = PxScale::from(TEXT_SIZE * scale);
    let scaled = font.as_scaled(size);
    // Fira Mono is monospaced: every glyph is as wide as this.
    let advance = scaled.h_advance(font.glyph_id('0'));
    let line = (scaled.height() + scaled.line_gap()).ceil();
    let pad = (PADDING * scale).round();

    let label_chars = rows.iter().map(|(l, _)| l.chars().count()).max();
    let value_column = label_chars.unwrap_or(0) + 2;
    let chars = rows
        .iter()
        .map(|(_, v)| value_column + v.chars().count())
        .max()
        .unwrap_or(0);
    let width = ((pad * 2.0 + advance * chars as f32).ceil() as u32).max(1);
    let height = ((pad * 2.0 + line * rows.len() as f32).ceil() as u32).max(1);

    let mut image = Image {
        width,
        height,
        rgba: BACKGROUND.repeat((width * height) as usize),
    };
    round_corners(&mut image, CORNER * scale);
    for (i, (label, value)) in rows.iter().enumerate() {
        let baseline = pad + scaled.ascent() + line * i as f32;
        draw_text(&mut image, &font, size, label, pad, baseline, LABEL);
        let x = pad + advance * value_column as f32;
        draw_text(&mut image, &font, size, value, x, baseline, VALUE);
    }
    image
}

/// `value`, cut to [`MAX_VALUE_CHARS`] with an ellipsis if it is longer.
fn shorten(value: &str) -> String {
    if value.chars().count() <= MAX_VALUE_CHARS {
        return value.to_string();
    }
    let mut short: String = value.chars().take(MAX_VALUE_CHARS - 1).collect();
    short.push('…');
    short
}

/// Clears the pixels outside a circle of `radius` in each corner.
fn round_corners(image: &mut Image, radius: f32) {
    let (w, h) = (image.width as f32, image.height as f32);
    for y in 0..image.height {
        for x in 0..image.width {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let cx = px.clamp(radius, w - radius);
            let cy = py.clamp(radius, h - radius);
            let outside = (px - cx).hypot(py - cy) - radius;
            if outside > 0.0 {
                let i = ((y * image.width + x) * 4 + 3) as usize;
                let keep = (1.0 - outside).clamp(0.0, 1.0);
                image.rgba[i] = (image.rgba[i] as f32 * keep) as u8;
            }
        }
    }
}

fn draw_text(
    image: &mut Image,
    font: &FontRef,
    size: PxScale,
    text: &str,
    x: f32,
    baseline: f32,
    color: [u8; 3],
) {
    let scaled = font.as_scaled(size);
    let mut x = x;
    for c in text.chars() {
        let id = font.glyph_id(c);
        let glyph = id.with_scale_and_position(size, point(x, baseline));
        x += scaled.h_advance(id);
        let Some(outlined) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outlined.px_bounds();
        outlined.draw(|gx, gy, coverage| {
            let px = bounds.min.x as i64 + gx as i64;
            let py = bounds.min.y as i64 + gy as i64;
            if px < 0 || py < 0 || px >= image.width as i64 || py >= image.height as i64 {
                return;
            }
            let i = ((py as u32 * image.width + px as u32) * 4) as usize;
            blend(&mut image.rgba[i..i + 4], color, coverage.clamp(0.0, 1.0));
        });
    }
}

/// Puts `color` at `coverage` over a straight-alpha pixel.
fn blend(pixel: &mut [u8], color: [u8; 3], coverage: f32) {
    let below = pixel[3] as f32 / 255.0;
    let alpha = coverage + below * (1.0 - coverage);
    if alpha <= 0.0 {
        return;
    }
    for c in 0..3 {
        let value =
            (color[c] as f32 * coverage + pixel[c] as f32 * below * (1.0 - coverage)) / alpha;
        pixel[c] = value.round() as u8;
    }
    pixel[3] = (alpha * 255.0).round() as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<(&'static str, String)> {
        vec![
            ("Frame rate", "host 60.0, shown 59.8".into()),
            ("Round trip", "0.4 ms".into()),
        ]
    }

    #[test]
    fn the_box_fits_the_longest_row_and_every_line() {
        let image = render(&rows(), 1.0);
        assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
        let longer = render(
            &[("Frame rate", "host 60.0, shown 59.8 and more".into())],
            1.0,
        );
        assert!(longer.width > image.width);
        assert!(longer.height < image.height);
    }

    #[test]
    fn text_is_drawn_in_light_pixels_on_the_dark_box() {
        let image = render(&rows(), 1.0);
        let light = image.rgba.chunks(4).filter(|p| p[0] > 200).count();
        assert!(light > 50, "only {light} light pixels");
    }

    #[test]
    fn a_larger_scale_factor_makes_a_larger_image() {
        let normal = render(&rows(), 1.0);
        let double = render(&rows(), 2.0);
        assert!(double.width > normal.width * 3 / 2);
        assert!(double.height > normal.height * 3 / 2);
    }

    #[test]
    fn long_values_are_cut_short_with_an_ellipsis() {
        assert_eq!(shorten("0.4 ms"), "0.4 ms");
        let long = "x".repeat(100);
        let short = shorten(&long);
        assert_eq!(short.chars().count(), MAX_VALUE_CHARS);
        assert!(short.ends_with('…'));
        assert_eq!(
            render(&[("Decoder", long)], 1.0).width,
            render(&[("Decoder", short)], 1.0).width
        );
    }

    #[test]
    fn corners_are_see_through() {
        let image = render(&rows(), 1.0);
        assert_eq!(image.rgba[3], 0);
        let middle = ((image.height / 2 * image.width + 1) * 4 + 3) as usize;
        assert_eq!(image.rgba[middle], BACKGROUND[3]);
    }
}

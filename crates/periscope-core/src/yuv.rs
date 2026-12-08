//! Decoded frames in NV12, the layout hardware decoders give, and the colour
//! rules both ends share.
//!
//! The viewer draws NV12 directly and turns it into colour on the GPU. Both
//! ends use BT.601 with limited range (16 to 235): OpenH264's own conversion
//! does, and the host's GPU path is set to match. If they disagreed, colours
//! would be slightly off.

/// A frame with a full-size plane of luma (Y), then a half-size plane of
/// chroma with U and V interleaved. Rows are packed with no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nv12 {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub uv: Vec<u8>,
}

impl Nv12 {
    /// The size of the chroma plane, in U-V pairs.
    pub fn chroma_size(width: u32, height: u32) -> (u32, u32) {
        (width.div_ceil(2), height.div_ceil(2))
    }

    /// Copies a frame out of planes that have padding at the end of each
    /// row, as a mapped GPU texture has.
    pub fn from_planes(
        width: u32,
        height: u32,
        y: &[u8],
        y_pitch: usize,
        uv: &[u8],
        uv_pitch: usize,
    ) -> Self {
        let (cw, ch) = Self::chroma_size(width, height);
        Self {
            width,
            height,
            y: pack_rows(y, y_pitch, width as usize, height as usize),
            uv: pack_rows(uv, uv_pitch, cw as usize * 2, ch as usize),
        }
    }

    /// Builds a frame from separate U and V planes (I420), as OpenH264 gives.
    /// `strides` are the row pitches of Y, U and V.
    pub fn from_i420(
        width: u32,
        height: u32,
        (y, u, v): (&[u8], &[u8], &[u8]),
        strides: (usize, usize, usize),
    ) -> Self {
        let (cw, ch) = Self::chroma_size(width, height);
        let (cw, ch) = (cw as usize, ch as usize);
        let mut uv = Vec::with_capacity(cw * ch * 2);
        for row in 0..ch {
            let u_row = &u[row * strides.1..][..cw];
            let v_row = &v[row * strides.2..][..cw];
            for (&u, &v) in u_row.iter().zip(v_row) {
                uv.push(u);
                uv.push(v);
            }
        }
        Self {
            width,
            height,
            y: pack_rows(y, strides.0, width as usize, height as usize),
            uv,
        }
    }

    /// Converts to RGBA on the CPU. Only for snapshots: the window does this
    /// on the GPU, with the same numbers (see the viewer's shader).
    pub fn to_rgba(&self) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let cw = Self::chroma_size(self.width, self.height).0 as usize;
        let mut rgba = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            let y_row = &self.y[row * w..][..w];
            let uv_row = &self.uv[(row / 2) * cw * 2..][..cw * 2];
            for (col, &y) in y_row.iter().enumerate() {
                let (u, v) = (uv_row[(col / 2) * 2], uv_row[(col / 2) * 2 + 1]);
                let [r, g, b] = to_rgb(y, u, v);
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        rgba
    }
}

/// One pixel from BT.601 limited range to RGB.
pub fn to_rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = y as i32 - 16;
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
    [
        clamp(298 * c + 409 * e),
        clamp(298 * c - 100 * d - 208 * e),
        clamp(298 * c + 516 * d),
    ]
}

fn pack_rows(src: &[u8], pitch: usize, row_len: usize, rows: usize) -> Vec<u8> {
    if pitch == row_len {
        return src[..row_len * rows].to_vec();
    }
    let mut out = Vec::with_capacity(row_len * rows);
    for row in 0..rows {
        out.extend_from_slice(&src[row * pitch..][..row_len]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 2)
    }

    #[test]
    fn limited_range_ends_are_black_and_white() {
        assert_eq!(to_rgb(16, 128, 128), [0, 0, 0]);
        assert_eq!(to_rgb(235, 128, 128), [255, 255, 255]);
        assert!(close(to_rgb(126, 128, 128), [128, 128, 128]));
    }

    #[test]
    fn red_comes_back_as_openh264_encoded_it() {
        // OpenH264 turns pure red into these values (BT.601, limited range).
        assert!(close(to_rgb(82, 90, 240), [255, 0, 0]));
    }

    #[test]
    fn i420_planes_are_interleaved_and_padding_dropped() {
        // 4x2 pixels: Y rows padded to 6 bytes, U and V rows to 3.
        let y = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0];
        let u = [10, 11, 0];
        let v = [20, 21, 0];
        let frame = Nv12::from_i420(4, 2, (&y, &u, &v), (6, 3, 3));
        assert_eq!(frame.y, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame.uv, [10, 20, 11, 21]);
    }

    #[test]
    fn odd_sizes_round_the_chroma_plane_up() {
        assert_eq!(Nv12::chroma_size(5, 3), (3, 2));
        let frame = Nv12::from_planes(3, 1, &[1, 2, 3, 9], 4, &[5, 6, 7, 8, 9], 5);
        assert_eq!(frame.y, [1, 2, 3]);
        assert_eq!(frame.uv, [5, 6, 7, 8]);
        assert_eq!(frame.to_rgba().len(), 3 * 4);
    }
}

//! Facts about H.264 frames in Annex B form, with a start code before each
//! NAL unit. Every encoder periscope uses gives this form, and every decoder
//! takes it.

/// An IDR slice: the frame can be decoded without any earlier one.
pub const NAL_IDR: u8 = 5;
/// A sequence parameter set, which a decoder needs before the first frame.
pub const NAL_SPS: u8 = 7;
/// A picture parameter set, which a decoder needs before the first frame.
pub const NAL_PPS: u8 = 8;

/// The type of each NAL unit in `data`, in order.
pub fn nal_types(data: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut i = 0;
    // A 4-byte start code (00 00 00 01) ends with a 3-byte one.
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            types.push(data[i + 3] & 0x1f);
            i += 4;
        } else {
            i += 1;
        }
    }
    types
}

/// Whether a viewer can start decoding at this frame.
pub fn is_keyframe(data: &[u8]) -> bool {
    nal_types(data).contains(&NAL_IDR)
}

/// Whether the frame carries both parameter sets. A keyframe without them
/// is useless to a viewer that joins late.
pub fn has_parameter_sets(data: &[u8]) -> bool {
    let types = nal_types(data);
    types.contains(&NAL_SPS) && types.contains(&NAL_PPS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_types_are_read_after_three_and_four_byte_start_codes() {
        let data = [
            0, 0, 0, 1, 0x67, 1, 2, // SPS, 4-byte start code
            0, 0, 1, 0x68, 3, // PPS, 3-byte start code
            0, 0, 0, 1, 0x65, 4, 5, 6, // IDR slice
        ];
        assert_eq!(nal_types(&data), [NAL_SPS, NAL_PPS, NAL_IDR]);
        assert!(is_keyframe(&data));
        assert!(has_parameter_sets(&data));
    }

    #[test]
    fn a_frame_of_plain_slices_is_not_a_keyframe() {
        let data = [0, 0, 0, 1, 0x41, 9, 9, 0, 0, 1, 0x41, 8];
        assert_eq!(nal_types(&data), [1, 1]);
        assert!(!is_keyframe(&data));
        assert!(!has_parameter_sets(&data));
    }

    #[test]
    fn a_keyframe_without_parameter_sets_is_noticed() {
        let data = [0, 0, 0, 1, 0x65, 1, 2, 3];
        assert!(is_keyframe(&data));
        assert!(!has_parameter_sets(&data));
    }
}

//! How encoded video frames travel as QUIC datagrams.
//!
//! A frame is usually bigger than one datagram, so the host cuts it into
//! chunks with a small header, and the viewer puts them back together.
//! Datagrams can be lost or arrive out of order. The viewer never waits for a
//! lost chunk: it drops the frame, asks for a keyframe, and skips frames until
//! one arrives, because a frame that refers to a lost one would decode as garbage.

use anyhow::ensure;

/// Bytes of header in front of each chunk.
pub const HEADER_LEN: usize = 9;

const FLAG_KEYFRAME: u8 = 1;

/// One encoded frame, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub id: u32,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// Cuts a frame into datagrams of at most `max_datagram` bytes.
pub fn packetize(frame: &EncodedFrame, max_datagram: usize) -> anyhow::Result<Vec<Vec<u8>>> {
    ensure!(
        max_datagram > HEADER_LEN,
        "datagrams of {max_datagram} bytes are too small for video"
    );
    let chunk_len = max_datagram - HEADER_LEN;
    let count = frame.data.len().div_ceil(chunk_len).max(1);
    ensure!(
        count <= u16::MAX as usize,
        "frame of {} bytes needs too many datagrams",
        frame.data.len()
    );
    let flags = if frame.keyframe { FLAG_KEYFRAME } else { 0 };
    let mut chunks = Vec::with_capacity(count);
    for index in 0..count {
        let start = index * chunk_len;
        let end = (start + chunk_len).min(frame.data.len());
        let mut datagram = Vec::with_capacity(HEADER_LEN + end - start);
        datagram.extend_from_slice(&frame.id.to_le_bytes());
        datagram.extend_from_slice(&(index as u16).to_le_bytes());
        datagram.extend_from_slice(&(count as u16).to_le_bytes());
        datagram.push(flags);
        datagram.extend_from_slice(&frame.data[start..end]);
        chunks.push(datagram);
    }
    Ok(chunks)
}

/// What the viewer should do after a datagram arrives.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    /// A frame that is complete and safe to decode.
    pub frame: Option<EncodedFrame>,
    /// Video was lost: ask the host for a keyframe.
    pub request_keyframe: bool,
}

/// Puts chunks back together into frames, on the viewer.
#[derive(Debug)]
pub struct Reassembler {
    current: Option<Partial>,
    last_delivered: Option<u32>,
    /// True until a keyframe arrives: at the start, and after any loss.
    waiting_for_keyframe: bool,
}

#[derive(Debug)]
struct Partial {
    id: u32,
    keyframe: bool,
    chunks: Vec<Option<Vec<u8>>>,
    received: usize,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            current: None,
            last_delivered: None,
            waiting_for_keyframe: true,
        }
    }

    /// Takes one datagram. A malformed datagram is an error and changes nothing.
    pub fn push(&mut self, datagram: &[u8]) -> anyhow::Result<Pushed> {
        ensure!(datagram.len() >= HEADER_LEN, "video datagram is too short");
        let id = u32::from_le_bytes(datagram[0..4].try_into().expect("4 bytes"));
        let index = u16::from_le_bytes(datagram[4..6].try_into().expect("2 bytes")) as usize;
        let count = u16::from_le_bytes(datagram[6..8].try_into().expect("2 bytes")) as usize;
        let keyframe = datagram[8] & FLAG_KEYFRAME != 0;
        ensure!(
            index < count,
            "video chunk {index} of {count} is out of range"
        );

        let mut pushed = Pushed::default();

        // A chunk of a frame already delivered or given up on.
        if self.last_delivered.is_some_and(|last| id <= last)
            || self.current.as_ref().is_some_and(|p| id < p.id)
        {
            return Ok(pushed);
        }

        if self.current.as_ref().is_none_or(|p| p.id != id) {
            // A newer frame started before the current one was complete.
            if self.current.take().is_some() {
                self.lost(&mut pushed);
            }
            self.current = Some(Partial {
                id,
                keyframe,
                chunks: vec![None; count],
                received: 0,
            });
        }

        let partial = self.current.as_mut().expect("set above");
        ensure!(
            partial.chunks.len() == count,
            "video chunks of frame {id} disagree on the chunk count"
        );
        if partial.chunks[index].is_none() {
            partial.chunks[index] = Some(datagram[HEADER_LEN..].to_vec());
            partial.received += 1;
        }
        if partial.received < count {
            return Ok(pushed);
        }

        let partial = self.current.take().expect("set above");
        // Whole frames can go missing without a trace except the gap in ids.
        if self
            .last_delivered
            .is_some_and(|last| id != last.wrapping_add(1))
        {
            self.lost(&mut pushed);
        }
        self.last_delivered = Some(id);
        if partial.keyframe {
            self.waiting_for_keyframe = false;
        }
        if self.waiting_for_keyframe {
            return Ok(pushed);
        }
        pushed.frame = Some(EncodedFrame {
            id,
            keyframe: partial.keyframe,
            data: partial.chunks.into_iter().flatten().flatten().collect(),
        });
        Ok(pushed)
    }

    fn lost(&mut self, pushed: &mut Pushed) {
        self.waiting_for_keyframe = true;
        pushed.request_keyframe = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(id: u32, keyframe: bool, len: usize) -> EncodedFrame {
        EncodedFrame {
            id,
            keyframe,
            data: (0..len).map(|i| (i * 7 + id as usize) as u8).collect(),
        }
    }

    /// Pushes every datagram and returns the frames that came out.
    fn feed(r: &mut Reassembler, datagrams: &[Vec<u8>]) -> (Vec<EncodedFrame>, bool) {
        let mut frames = Vec::new();
        let mut requested = false;
        for d in datagrams {
            let pushed = r.push(d).unwrap();
            frames.extend(pushed.frame);
            requested |= pushed.request_keyframe;
        }
        (frames, requested)
    }

    #[test]
    fn a_frame_cut_into_chunks_comes_back_whole() {
        let f = frame(0, true, 5000);
        let chunks = packetize(&f, 1200).unwrap();
        assert_eq!(chunks.len(), 5);
        assert!(chunks.iter().all(|c| c.len() <= 1200));
        let (frames, requested) = feed(&mut Reassembler::new(), &chunks);
        assert_eq!(frames, vec![f]);
        assert!(!requested);
    }

    #[test]
    fn chunks_out_of_order_and_repeated_still_make_one_frame() {
        let f = frame(0, true, 3000);
        let mut chunks = packetize(&f, 1000).unwrap();
        chunks.reverse();
        chunks.push(chunks[0].clone());
        let (frames, _) = feed(&mut Reassembler::new(), &chunks);
        assert_eq!(frames, vec![f]);
    }

    #[test]
    fn frames_before_the_first_keyframe_are_skipped() {
        let mut r = Reassembler::new();
        let (frames, _) = feed(&mut r, &packetize(&frame(0, false, 10), 100).unwrap());
        assert!(frames.is_empty());
        let (frames, _) = feed(&mut r, &packetize(&frame(1, true, 10), 100).unwrap());
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn a_lost_chunk_asks_for_a_keyframe_and_skips_until_one_arrives() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 300), 100).unwrap());

        // Frame 1 loses its last chunk; frame 2 starts.
        let mut lossy = packetize(&frame(1, false, 300), 100).unwrap();
        lossy.pop();
        let (frames, requested) = feed(&mut r, &lossy);
        assert!(frames.is_empty() && !requested);
        let (frames, requested) = feed(&mut r, &packetize(&frame(2, false, 300), 100).unwrap());
        assert!(frames.is_empty(), "frame 2 refers to the lost frame 1");
        assert!(requested);

        let (frames, _) = feed(&mut r, &packetize(&frame(3, true, 300), 100).unwrap());
        assert_eq!(frames.iter().map(|f| f.id).collect::<Vec<_>>(), [3]);
        let (frames, _) = feed(&mut r, &packetize(&frame(4, false, 300), 100).unwrap());
        assert_eq!(frames.iter().map(|f| f.id).collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn a_frame_lost_whole_is_noticed_by_the_gap_in_ids() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        let (frames, requested) = feed(&mut r, &packetize(&frame(2, false, 10), 100).unwrap());
        assert!(frames.is_empty());
        assert!(requested);
    }

    #[test]
    fn late_chunks_of_an_old_frame_are_ignored() {
        let mut r = Reassembler::new();
        let old = packetize(&frame(0, true, 300), 100).unwrap();
        feed(&mut r, &old[..1]);
        feed(&mut r, &packetize(&frame(1, true, 10), 100).unwrap());
        let (frames, requested) = feed(&mut r, &old[1..]);
        assert!(frames.is_empty() && !requested);
    }

    #[test]
    fn malformed_datagrams_are_errors() {
        let mut r = Reassembler::new();
        assert!(r.push(&[0; 4]).is_err());
        let mut bad = packetize(&frame(0, true, 10), 100).unwrap().remove(0);
        bad[4] = 5; // chunk 5 of 1
        assert!(r.push(&bad).is_err());
        assert!(packetize(&frame(0, true, 10), HEADER_LEN).is_err());
    }
}

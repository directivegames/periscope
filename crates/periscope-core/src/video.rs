//! How encoded video frames travel as QUIC datagrams.
//!
//! A frame is usually bigger than one datagram, so the host cuts it into
//! chunks with a small header, and the viewer puts them back together.
//! Datagrams can be lost or arrive out of order. The viewer never waits for a
//! lost chunk: it drops the frame, asks for a keyframe, and skips frames until
//! one arrives, because a frame that refers to a lost one would decode as garbage.
//!
//! Parity datagrams let the viewer rebuild a lost chunk instead. The chunks
//! of a frame are dealt into groups, the way cards are dealt: chunk `i` is
//! in group `i % groups`. Each group gets one parity datagram, the XOR of
//! its chunks, which rebuilds any one chunk lost from that group. Dealt
//! groups survive a burst of losses up to `groups` datagrams long, which is
//! how Wi-Fi tends to lose them.

use anyhow::ensure;

/// Bytes of header in front of each chunk.
pub const HEADER_LEN: usize = 9;

const FLAG_KEYFRAME: u8 = 1;
/// A parity datagram. Its `index` is the group, its `count` the frame's
/// chunk count. Its payload is the number of groups (2 bytes), the XOR of
/// the lengths of the group's chunks (2 bytes), and the XOR of their bytes.
const FLAG_PARITY: u8 = 2;

/// Bytes a parity datagram has before the XOR of the chunks.
const PARITY_HEADER_LEN: usize = 4;

/// Chunks per parity datagram that hosts send: one more datagram for every
/// eight, so about 12% more bitrate.
pub const PARITY_GROUP: usize = 8;

/// Small frames get at least this many groups, or one per chunk, so a
/// short burst of losses does not take a whole frame. They cost little.
const MIN_GROUPS: usize = 4;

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
    cut(frame, max_datagram - HEADER_LEN)
}

/// Cuts a frame into datagrams of at most `max_datagram` bytes, then adds
/// one parity datagram for each `group_size` chunks.
pub fn packetize_with_parity(
    frame: &EncodedFrame,
    max_datagram: usize,
    group_size: usize,
) -> anyhow::Result<Vec<Vec<u8>>> {
    ensure!(
        max_datagram > HEADER_LEN + PARITY_HEADER_LEN,
        "datagrams of {max_datagram} bytes are too small for video"
    );
    ensure!(group_size > 0, "a parity group needs a chunk");
    let mut datagrams = cut(frame, max_datagram - HEADER_LEN - PARITY_HEADER_LEN)?;
    let count = datagrams.len();
    let groups = count.div_ceil(group_size).max(count.min(MIN_GROUPS));
    let flags = datagrams[0][8] | FLAG_PARITY;
    for group in 0..groups {
        let members = (group..count).step_by(groups);
        let longest = members
            .clone()
            .map(|i| datagrams[i].len() - HEADER_LEN)
            .max()
            .unwrap_or(0);
        let mut parity = Vec::with_capacity(HEADER_LEN + PARITY_HEADER_LEN + longest);
        parity.extend_from_slice(&frame.id.to_le_bytes());
        parity.extend_from_slice(&(group as u16).to_le_bytes());
        parity.extend_from_slice(&(count as u16).to_le_bytes());
        parity.push(flags);
        parity.extend_from_slice(&(groups as u16).to_le_bytes());
        let mut lengths = 0u16;
        let mut bytes = vec![0u8; longest];
        for i in members {
            let chunk = &datagrams[i][HEADER_LEN..];
            lengths ^= chunk.len() as u16;
            xor_into(&mut bytes, chunk);
        }
        parity.extend_from_slice(&lengths.to_le_bytes());
        parity.extend_from_slice(&bytes);
        datagrams.push(parity);
    }
    Ok(datagrams)
}

fn xor_into(into: &mut [u8], from: &[u8]) {
    for (a, b) in into.iter_mut().zip(from) {
        *a ^= b;
    }
}

/// Cuts a frame into chunks of `chunk_len` bytes, each with its header.
fn cut(frame: &EncodedFrame, chunk_len: usize) -> anyhow::Result<Vec<Vec<u8>>> {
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
    /// A lost chunk was rebuilt from parity.
    pub rebuilt: bool,
}

/// Puts chunks back together into frames, on the viewer.
#[derive(Debug)]
pub struct Reassembler {
    current: Option<Partial>,
    /// The newest frame delivered, skipped or given up on. Chunks of it and
    /// of older frames are ignored.
    finished: Option<u32>,
    /// True until a keyframe arrives: at the start, and after any loss.
    waiting_for_keyframe: bool,
}

#[derive(Debug)]
struct Partial {
    id: u32,
    keyframe: bool,
    chunks: Vec<Option<Vec<u8>>>,
    received: usize,
    /// Parity payloads by group, once the first one says the group size.
    parity: Vec<Option<Vec<u8>>>,
}

impl Partial {
    /// Rebuilds the one chunk missing from `group`, if only one is missing
    /// and its parity is here. Returns whether it did.
    fn rebuild(&mut self, group: usize) -> anyhow::Result<bool> {
        let groups = self.parity.len();
        let Some(Some(parity)) = self.parity.get(group) else {
            return Ok(false);
        };
        let count = self.chunks.len();
        let mut missing = (group..count)
            .step_by(groups)
            .filter(|&i| self.chunks[i].is_none());
        let (Some(lost), None) = (missing.next(), missing.next()) else {
            return Ok(false);
        };
        let mut len = u16::from_le_bytes([parity[2], parity[3]]) as usize;
        let mut bytes = parity[PARITY_HEADER_LEN..].to_vec();
        for i in (group..count).step_by(groups).filter(|&i| i != lost) {
            let chunk = self.chunks[i].as_ref().expect("only one is missing");
            len ^= chunk.len();
            xor_into(&mut bytes, chunk);
        }
        ensure!(
            len <= bytes.len(),
            "parity of frame {} rebuilds a chunk of {len} bytes from {}",
            self.id,
            bytes.len()
        );
        bytes.truncate(len);
        self.chunks[lost] = Some(bytes);
        self.received += 1;
        Ok(true)
    }
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether frame `a` comes after frame `b`. Ids wrap around, so this
/// compares the distance between them, not the numbers.
fn is_newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            current: None,
            finished: None,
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
        let is_parity = datagram[8] & FLAG_PARITY != 0;
        ensure!(
            index < count,
            "video chunk {index} of {count} is out of range"
        );
        let parity_group = if is_parity {
            let payload = &datagram[HEADER_LEN..];
            ensure!(
                payload.len() >= PARITY_HEADER_LEN,
                "video parity datagram is too short"
            );
            let groups = u16::from_le_bytes([payload[0], payload[1]]) as usize;
            ensure!(
                (1..=count).contains(&groups) && index < groups,
                "video parity group {index} of {groups} is out of range"
            );
            Some(groups)
        } else {
            None
        };

        let mut pushed = Pushed::default();

        // A chunk of a frame already delivered or given up on.
        if self.finished.is_some_and(|done| !is_newer(id, done))
            || self.current.as_ref().is_some_and(|p| is_newer(p.id, id))
        {
            return Ok(pushed);
        }

        if self.current.as_ref().is_none_or(|p| p.id != id) {
            // A newer frame started. The current one, if any, will not be
            // complete, and frames between the two went missing whole.
            let dropped = self.current.take();
            let previous = dropped.as_ref().map(|p| p.id).or(self.finished);
            let gap = previous.is_some_and(|prev| id != prev.wrapping_add(1));
            if dropped.is_some() || gap {
                // A lost frame we know nothing about, or a lost keyframe,
                // may be the keyframe already asked for: ask again.
                let maybe_keyframe = gap || dropped.as_ref().is_some_and(|p| p.keyframe);
                self.lost(&mut pushed, keyframe, maybe_keyframe);
            }
            self.current = Some(Partial {
                id,
                keyframe,
                chunks: vec![None; count],
                received: 0,
                parity: Vec::new(),
            });
        }

        let partial = self.current.as_mut().expect("set above");
        ensure!(
            partial.chunks.len() == count,
            "video chunks of frame {id} disagree on the chunk count"
        );
        let group = if let Some(groups) = parity_group {
            if partial.parity.is_empty() {
                partial.parity = vec![None; groups];
            }
            ensure!(
                partial.parity.len() == groups,
                "video parity of frame {id} disagrees on the number of groups"
            );
            if partial.parity[index].is_none() {
                partial.parity[index] = Some(datagram[HEADER_LEN..].to_vec());
            }
            Some(index)
        } else {
            if partial.chunks[index].is_none() {
                partial.chunks[index] = Some(datagram[HEADER_LEN..].to_vec());
                partial.received += 1;
            }
            (!partial.parity.is_empty()).then(|| index % partial.parity.len())
        };
        if let Some(group) = group
            && partial.received < count
        {
            pushed.rebuilt = partial.rebuild(group)?;
        }
        if partial.received < count {
            return Ok(pushed);
        }

        let partial = self.current.take().expect("set above");
        self.finished = Some(id);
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

    /// Drops any frame in progress and skips frames until a keyframe, for a
    /// viewer that had to throw away a frame it already had. The caller
    /// asks the host for the keyframe.
    pub fn skip_to_keyframe(&mut self) {
        if let Some(partial) = self.current.take() {
            self.finished = Some(partial.id);
        }
        self.waiting_for_keyframe = true;
    }

    /// Gives up on a frame still missing chunks, and skips frames until a
    /// keyframe. Returns true if there was one: the caller should then ask
    /// the host for a keyframe. The viewer calls this when no datagram has
    /// come for a while, so a lost last chunk on a still screen is noticed.
    pub fn give_up_partial(&mut self) -> bool {
        let Some(partial) = self.current.take() else {
            return false;
        };
        self.finished = Some(partial.id);
        self.waiting_for_keyframe = true;
        true
    }

    /// Frames are being skipped until a keyframe arrives.
    pub fn waiting_for_keyframe(&self) -> bool {
        self.waiting_for_keyframe
    }

    /// Video was lost before a frame that is a keyframe if `next_is_keyframe`.
    /// That keyframe is the recovery, so it does not ask for another. While
    /// already waiting, it asks again only if the lost frame may have been
    /// the keyframe asked for.
    fn lost(&mut self, pushed: &mut Pushed, next_is_keyframe: bool, maybe_keyframe: bool) {
        if !next_is_keyframe && (!self.waiting_for_keyframe || maybe_keyframe) {
            pushed.request_keyframe = true;
        }
        self.waiting_for_keyframe = true;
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
        assert_eq!(ids(&frames), [3]);
        let (frames, _) = feed(&mut r, &packetize(&frame(4, false, 300), 100).unwrap());
        assert_eq!(ids(&frames), [4]);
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

    fn ids(frames: &[EncodedFrame]) -> Vec<u32> {
        frames.iter().map(|f| f.id).collect()
    }

    #[test]
    fn frame_ids_keep_working_across_the_wrap() {
        let mut r = Reassembler::new();
        let start = u32::MAX - 1;
        let late = packetize(&frame(u32::MAX, false, 300), 100).unwrap();
        let mut delivered = Vec::new();
        for (id, key) in [(start, true), (u32::MAX, false), (0, false), (1, false)] {
            let (frames, requested) = feed(&mut r, &packetize(&frame(id, key, 300), 100).unwrap());
            assert!(!requested, "frame {id} asked for a keyframe");
            delivered.extend(frames);
        }
        assert_eq!(ids(&delivered), [start, u32::MAX, 0, 1]);
        // A repeated chunk from before the wrap is old, not new.
        let (frames, requested) = feed(&mut r, &late[..1]);
        assert!(frames.is_empty() && !requested);
        let (frames, _) = feed(&mut r, &packetize(&frame(2, false, 10), 100).unwrap());
        assert_eq!(ids(&frames), [2]);
    }

    #[test]
    fn a_keyframe_after_a_gap_is_delivered_without_asking_for_another() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        let (frames, requested) = feed(&mut r, &packetize(&frame(2, true, 10), 100).unwrap());
        assert_eq!(ids(&frames), [2]);
        assert!(!requested);
        assert!(!r.waiting_for_keyframe());
    }

    #[test]
    fn a_keyframe_after_a_lost_chunk_is_delivered_without_asking_for_another() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        let mut lossy = packetize(&frame(1, false, 300), 100).unwrap();
        lossy.pop();
        feed(&mut r, &lossy);
        let (frames, requested) = feed(&mut r, &packetize(&frame(2, true, 300), 100).unwrap());
        assert_eq!(ids(&frames), [2]);
        assert!(!requested);
    }

    #[test]
    fn one_loss_asks_for_a_keyframe_once() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        let mut lossy = packetize(&frame(1, false, 300), 100).unwrap();
        lossy.pop();
        feed(&mut r, &lossy);
        // Frame 2's first chunk notices the loss, and its last must not
        // ask again.
        let chunks = packetize(&frame(2, false, 300), 100).unwrap();
        let asks: Vec<bool> = chunks
            .iter()
            .map(|c| r.push(c).unwrap().request_keyframe)
            .collect();
        assert!(asks.len() > 1);
        assert!(asks[0]);
        assert!(asks[1..].iter().all(|ask| !ask));
        // Later delta frames while waiting do not ask either.
        let (_, requested) = feed(&mut r, &packetize(&frame(3, false, 10), 100).unwrap());
        assert!(!requested);
    }

    #[test]
    fn a_lost_keyframe_while_waiting_asks_again() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        let (_, requested) = feed(&mut r, &packetize(&frame(2, false, 10), 100).unwrap());
        assert!(requested);
        // The keyframe that answers loses a chunk.
        let mut lossy = packetize(&frame(3, true, 300), 100).unwrap();
        lossy.pop();
        feed(&mut r, &lossy);
        let (frames, requested) = feed(&mut r, &packetize(&frame(4, false, 10), 100).unwrap());
        assert!(frames.is_empty());
        assert!(requested);
    }

    #[test]
    fn skip_to_keyframe_drops_the_partial_frame_and_waits() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        let chunks = packetize(&frame(1, false, 300), 100).unwrap();
        feed(&mut r, &chunks[..2]);
        r.skip_to_keyframe();
        assert!(r.waiting_for_keyframe());
        // The rest of frame 1 is ignored, and delta frames are skipped.
        let (frames, requested) = feed(&mut r, &chunks[2..]);
        assert!(frames.is_empty() && !requested);
        let (frames, requested) = feed(&mut r, &packetize(&frame(2, false, 10), 100).unwrap());
        assert!(frames.is_empty() && !requested);
        let (frames, _) = feed(&mut r, &packetize(&frame(3, true, 10), 100).unwrap());
        assert_eq!(ids(&frames), [3]);
        assert!(!r.waiting_for_keyframe());
    }

    #[test]
    fn give_up_partial_drops_a_frame_missing_its_last_chunk() {
        let mut r = Reassembler::new();
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        assert!(!r.give_up_partial(), "nothing is pending");
        assert!(!r.waiting_for_keyframe());

        let mut chunks = packetize(&frame(1, false, 300), 100).unwrap();
        let last = chunks.pop().unwrap();
        feed(&mut r, &chunks);
        assert!(r.give_up_partial());
        assert!(r.waiting_for_keyframe());
        assert!(!r.give_up_partial(), "it was given up already");

        // The last chunk arriving late does not bring frame 1 back.
        let pushed = r.push(&last).unwrap();
        assert!(pushed.frame.is_none() && !pushed.request_keyframe);
        let (frames, _) = feed(&mut r, &packetize(&frame(2, true, 10), 100).unwrap());
        assert_eq!(ids(&frames), [2]);
    }

    #[test]
    fn a_new_reassembler_waits_for_a_keyframe() {
        let mut r = Reassembler::new();
        assert!(r.waiting_for_keyframe());
        feed(&mut r, &packetize(&frame(0, true, 10), 100).unwrap());
        assert!(!r.waiting_for_keyframe());
    }

    /// The datagrams of `f` with parity, without the data chunks in `lose`.
    fn with_parity_losing(f: &EncodedFrame, max: usize, lose: &[usize]) -> Vec<Vec<u8>> {
        packetize_with_parity(f, max, PARITY_GROUP)
            .unwrap()
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !lose.contains(i))
            .map(|(_, d)| d)
            .collect()
    }

    #[test]
    fn parity_adds_one_datagram_for_each_eight_chunks() {
        let f = frame(0, true, 100 * 40);
        let datagrams = packetize_with_parity(&f, 100 + HEADER_LEN + 4, PARITY_GROUP).unwrap();
        // 40 chunks in 5 groups.
        assert_eq!(datagrams.len(), 45);
        let mut r = Reassembler::new();
        let (frames, requested) = feed(&mut r, &datagrams);
        assert_eq!(frames, vec![f]);
        assert!(!requested);
    }

    #[test]
    fn a_lost_chunk_is_rebuilt_from_parity_without_asking_for_a_keyframe() {
        let mut r = Reassembler::new();
        let key = frame(0, true, 5000);
        feed(
            &mut r,
            &packetize_with_parity(&key, 1200, PARITY_GROUP).unwrap(),
        );
        // Losing the last chunk, which is shorter than the others.
        let next = frame(1, false, 5000);
        let count = 5000usize.div_ceil(1200 - HEADER_LEN - 4);
        let mut rebuilt = false;
        let mut frames = Vec::new();
        for d in with_parity_losing(&next, 1200, &[count - 1]) {
            let pushed = r.push(&d).unwrap();
            assert!(!pushed.request_keyframe);
            rebuilt |= pushed.rebuilt;
            frames.extend(pushed.frame);
        }
        assert!(rebuilt);
        assert_eq!(frames, vec![next]);
    }

    #[test]
    fn a_burst_of_losses_is_rebuilt_when_each_group_loses_one() {
        let mut r = Reassembler::new();
        // 40 chunks in 5 groups: five lost in a row are one from each group.
        let f = frame(0, true, 100 * 40);
        let datagrams = with_parity_losing(&f, 100 + HEADER_LEN + 4, &[10, 11, 12, 13, 14]);
        let (frames, requested) = feed(&mut r, &datagrams);
        assert_eq!(frames, vec![f]);
        assert!(!requested);
    }

    #[test]
    fn two_losses_in_one_group_still_ask_for_a_keyframe() {
        let mut r = Reassembler::new();
        let f = frame(0, true, 100 * 40);
        feed(
            &mut r,
            &with_parity_losing(&f, 100 + HEADER_LEN + 4, &[0, 5]),
        );
        let (frames, requested) = feed(
            &mut r,
            &packetize_with_parity(&frame(1, false, 10), 100, PARITY_GROUP).unwrap(),
        );
        assert!(frames.is_empty());
        assert!(requested);
    }

    #[test]
    fn a_small_frame_survives_a_burst_of_losses() {
        let mut r = Reassembler::new();
        // 3 chunks get a parity each: losing two in a row is repaired.
        let f = frame(0, true, 300);
        let datagrams = with_parity_losing(&f, 100 + HEADER_LEN + 4, &[0, 1]);
        assert_eq!(datagrams.len(), 4);
        let (frames, requested) = feed(&mut r, &datagrams);
        assert_eq!(frames, vec![f]);
        assert!(!requested);
    }

    #[test]
    fn parity_arriving_before_the_chunks_still_rebuilds() {
        let mut r = Reassembler::new();
        let f = frame(0, true, 100 * 9);
        let mut datagrams = with_parity_losing(&f, 100 + HEADER_LEN + 4, &[4]);
        datagrams.reverse();
        let (frames, _) = feed(&mut r, &datagrams);
        assert_eq!(frames, vec![f]);
    }

    #[test]
    fn malformed_datagrams_are_errors() {
        let mut r = Reassembler::new();
        assert!(r.push(&[0; 4]).is_err());
        let mut bad = packetize(&frame(0, true, 10), 100).unwrap().remove(0);
        bad[4] = 5; // chunk 5 of 1
        assert!(r.push(&bad).is_err());
        assert!(packetize(&frame(0, true, 10), HEADER_LEN).is_err());
        let mut parity = packetize_with_parity(&frame(0, true, 10), 100, 8)
            .unwrap()
            .remove(1);
        parity[HEADER_LEN] = 0; // no groups
        parity[HEADER_LEN + 1] = 0;
        assert!(r.push(&parity).is_err());
    }
}

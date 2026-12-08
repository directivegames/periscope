//! Messages on the reliable control stream, and how they are written as bytes.
//!
//! Each message goes on the stream as a little-endian `u32` length and then
//! the message itself. Video does not use this stream; see [`crate::video`].

use anyhow::{Context, bail, ensure};

/// The largest control message either end accepts. Control messages are small;
/// a bigger length means a broken or hostile peer.
pub const MAX_MESSAGE_LEN: usize = 64 * 1024;

/// A mouse button, as the viewer reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Input the viewer sends to the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    /// The pointer position as a fraction of the host screen, 0.0 to 1.0 on
    /// each axis, so the host can map it to its own coordinates.
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseButton {
        button: MouseButton,
        pressed: bool,
    },
    /// Scroll in wheel lines. Positive `dy` scrolls up, positive `dx` scrolls right.
    Scroll {
        dx: f32,
        dy: f32,
    },
    /// A key by its USB HID usage code, so the two machines can have different
    /// layouts. See [`crate::keys`].
    Key {
        usage: u16,
        pressed: bool,
    },
}

/// A message on the control stream.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlMessage {
    /// The viewer's first message. `pair` asks to pair even if the host
    /// already trusts this viewer, because the viewer does not trust the host.
    Hello {
        protocol_version: u32,
        name: String,
        pair: bool,
    },
    /// The host accepted the viewer and is about to send video.
    Welcome {
        width: u32,
        height: u32,
    },
    /// The host's answer to `Hello` when the two must pair first. The viewer
    /// goes on with `Pake`. See [`crate::pairing`].
    NeedPairing,
    /// A SPAKE2 message, one each way.
    Pake(Vec<u8>),
    /// Proof of the pairing key: the viewer's first, then the host's.
    Proof(Vec<u8>),
    /// The host refused the viewer and will close the connection.
    Rejected {
        reason: String,
    },
    Input(InputEvent),
    /// The viewer lost video and cannot decode until the next keyframe.
    RequestKeyframe,
}

impl ControlMessage {
    /// The message with its length in front, ready to write to the stream.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        match self {
            ControlMessage::Hello {
                protocol_version,
                name,
                pair,
            } => {
                out.push(0);
                out.extend_from_slice(&protocol_version.to_le_bytes());
                put_str(&mut out, name);
                out.push(*pair as u8);
            }
            ControlMessage::Welcome { width, height } => {
                out.push(1);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
            }
            ControlMessage::Rejected { reason } => {
                out.push(2);
                put_str(&mut out, reason);
            }
            ControlMessage::Input(event) => {
                out.push(3);
                put_input(&mut out, event);
            }
            ControlMessage::RequestKeyframe => out.push(4),
            ControlMessage::NeedPairing => out.push(5),
            ControlMessage::Pake(bytes) => {
                out.push(6);
                put_bytes(&mut out, bytes);
            }
            ControlMessage::Proof(bytes) => {
                out.push(7);
                put_bytes(&mut out, bytes);
            }
        }
        let len = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&len.to_le_bytes());
        out
    }

    /// Reads one message, without the length that came before it.
    pub fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader(bytes);
        let message = match r.u8()? {
            0 => ControlMessage::Hello {
                protocol_version: r.u32()?,
                name: r.string()?,
                pair: r.bool()?,
            },
            1 => ControlMessage::Welcome {
                width: r.u32()?,
                height: r.u32()?,
            },
            2 => ControlMessage::Rejected {
                reason: r.string()?,
            },
            3 => ControlMessage::Input(read_input(&mut r)?),
            4 => ControlMessage::RequestKeyframe,
            5 => ControlMessage::NeedPairing,
            6 => ControlMessage::Pake(r.bytes()?),
            7 => ControlMessage::Proof(r.bytes()?),
            tag => bail!("unknown control message {tag}"),
        };
        ensure!(
            r.0.is_empty(),
            "control message has {} extra bytes",
            r.0.len()
        );
        Ok(message)
    }
}

/// Reads the length that comes before a message, and checks it.
pub fn decode_len(bytes: [u8; 4]) -> anyhow::Result<usize> {
    let len = u32::from_le_bytes(bytes) as usize;
    ensure!(
        len > 0 && len <= MAX_MESSAGE_LEN,
        "control message length {len} is out of range"
    );
    Ok(len)
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn put_input(out: &mut Vec<u8>, event: &InputEvent) {
    match *event {
        InputEvent::MouseMove { x, y } => {
            out.push(0);
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        InputEvent::MouseButton { button, pressed } => {
            out.push(1);
            out.push(match button {
                MouseButton::Left => 0,
                MouseButton::Right => 1,
                MouseButton::Middle => 2,
            });
            out.push(pressed as u8);
        }
        InputEvent::Scroll { dx, dy } => {
            out.push(2);
            out.extend_from_slice(&dx.to_le_bytes());
            out.extend_from_slice(&dy.to_le_bytes());
        }
        InputEvent::Key { usage, pressed } => {
            out.push(3);
            out.extend_from_slice(&usage.to_le_bytes());
            out.push(pressed as u8);
        }
    }
}

fn read_input(r: &mut Reader) -> anyhow::Result<InputEvent> {
    Ok(match r.u8()? {
        0 => InputEvent::MouseMove {
            x: r.f32()?,
            y: r.f32()?,
        },
        1 => InputEvent::MouseButton {
            button: match r.u8()? {
                0 => MouseButton::Left,
                1 => MouseButton::Right,
                2 => MouseButton::Middle,
                b => bail!("unknown mouse button {b}"),
            },
            pressed: r.bool()?,
        },
        2 => InputEvent::Scroll {
            dx: r.f32()?,
            dy: r.f32()?,
        },
        3 => InputEvent::Key {
            usage: r.u16()?,
            pressed: r.bool()?,
        },
        tag => bail!("unknown input event {tag}"),
    })
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> anyhow::Result<[u8; N]> {
        ensure!(self.0.len() >= N, "control message is cut short");
        let (head, rest) = self.0.split_at(N);
        self.0 = rest;
        Ok(head.try_into().expect("split_at gave N bytes"))
    }

    fn u8(&mut self) -> anyhow::Result<u8> {
        Ok(self.take::<1>()?[0])
    }

    fn bool(&mut self) -> anyhow::Result<bool> {
        Ok(self.u8()? != 0)
    }

    fn u16(&mut self) -> anyhow::Result<u16> {
        Ok(u16::from_le_bytes(self.take()?))
    }

    fn u32(&mut self) -> anyhow::Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn f32(&mut self) -> anyhow::Result<f32> {
        Ok(f32::from_le_bytes(self.take()?))
    }

    fn bytes(&mut self) -> anyhow::Result<Vec<u8>> {
        let len = self.u32()? as usize;
        ensure!(self.0.len() >= len, "control message is cut short");
        let (head, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(head.to_vec())
    }

    fn string(&mut self) -> anyhow::Result<String> {
        String::from_utf8(self.bytes()?).context("control message has a string that is not UTF-8")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(message: ControlMessage) {
        let bytes = message.encode();
        let len = decode_len(bytes[..4].try_into().unwrap()).unwrap();
        assert_eq!(len, bytes.len() - 4);
        assert_eq!(ControlMessage::decode(&bytes[4..]).unwrap(), message);
    }

    #[test]
    fn every_message_reads_back_as_it_was_written() {
        round_trip(ControlMessage::Hello {
            protocol_version: 2,
            name: "laptop".into(),
            pair: true,
        });
        round_trip(ControlMessage::NeedPairing);
        round_trip(ControlMessage::Pake(vec![1, 2, 3]));
        round_trip(ControlMessage::Proof(vec![0; 32]));
        round_trip(ControlMessage::Welcome {
            width: 2560,
            height: 1440,
        });
        round_trip(ControlMessage::Rejected {
            reason: "wrong code".into(),
        });
        round_trip(ControlMessage::RequestKeyframe);
        round_trip(ControlMessage::Input(InputEvent::MouseMove {
            x: 0.25,
            y: 1.0,
        }));
        round_trip(ControlMessage::Input(InputEvent::MouseButton {
            button: MouseButton::Middle,
            pressed: true,
        }));
        round_trip(ControlMessage::Input(InputEvent::Scroll {
            dx: -1.5,
            dy: 3.0,
        }));
        round_trip(ControlMessage::Input(InputEvent::Key {
            usage: 0xE3,
            pressed: false,
        }));
    }

    #[test]
    fn cut_short_or_padded_messages_are_errors() {
        let bytes = ControlMessage::Welcome {
            width: 1,
            height: 2,
        }
        .encode();
        assert!(ControlMessage::decode(&bytes[4..bytes.len() - 1]).is_err());
        let mut padded = bytes[4..].to_vec();
        padded.push(0);
        assert!(ControlMessage::decode(&padded).is_err());
        assert!(ControlMessage::decode(&[99]).is_err());
    }

    #[test]
    fn lengths_of_zero_or_over_the_limit_are_refused() {
        assert!(decode_len(0u32.to_le_bytes()).is_err());
        assert!(decode_len((MAX_MESSAGE_LEN as u32 + 1).to_le_bytes()).is_err());
        assert_eq!(decode_len(5u32.to_le_bytes()).unwrap(), 5);
    }
}

//! Messages on the reliable control stream, and how they are written as bytes.
//!
//! Each message goes on the stream as a little-endian `u32` length and then
//! the message itself. Video does not use this stream; see [`crate::video`].

use anyhow::{Context, bail, ensure};

/// The largest control message either end accepts. The biggest are clipboard
/// text and cursor images; a bigger length means a broken or hostile peer.
pub const MAX_MESSAGE_LEN: usize = 2 * 1024 * 1024;

/// The largest cursor image, in pixels on a side. Windows draws cursors up
/// to 256 pixels at large sizes and high DPI.
pub const MAX_CURSOR_SIZE: u16 = 256;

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

/// One of the host's screens, as the viewer shows them to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenInfo {
    /// The OS's name for it, such as `\\.\DISPLAY1`.
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// The host's mouse pointer image, RGBA with straight alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    pub width: u16,
    pub height: u16,
    /// The pixel in the image that is the pointer's actual position.
    pub hot_x: u16,
    pub hot_y: u16,
    pub rgba: Vec<u8>,
}

/// The host's side of the video, sent about once a second while a viewer
/// is connected. See [`crate::stats`].
#[derive(Debug, Clone, PartialEq)]
pub struct HostStats {
    /// Frames encoded and sent each second.
    pub fps: f32,
    /// The mean time to encode one frame.
    pub encode_ms: f32,
    /// What the encoder gave each second.
    pub bits_per_second: u64,
    /// Which capture and encoder the host uses, as its log says.
    pub encoder: String,
}

/// A message on the control stream.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlMessage {
    /// The viewer's first message. `pair` asks to pair even if the host
    /// already trusts this viewer, because the viewer does not trust the host.
    /// `app_version` is the viewer's Periscope version. It comes last and
    /// may be missing, so a host can still read an older viewer's `Hello`
    /// and say which of the two to update.
    Hello {
        protocol_version: u32,
        name: String,
        pair: bool,
        app_version: String,
    },
    /// The host accepted the viewer and is about to send video of
    /// `screens[current]`. `os` is `windows` or `macos`, for the keys the
    /// viewer swaps between the two.
    Welcome {
        screens: Vec<ScreenInfo>,
        current: u32,
        app_version: String,
        os: String,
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
    /// The viewer wants to see another of the host's screens.
    SelectScreen {
        index: u32,
    },
    /// The host now sends video of this screen, starting with frame id
    /// `first_frame`. Mouse positions are fractions of it from now on.
    ScreenChanged {
        index: u32,
        first_frame: u32,
    },
    /// The host's pointer looks like this from now on.
    CursorShape(CursorImage),
    /// Where the host's pointer is, as a fraction of the screen being sent.
    /// `visible` is false when it is hidden or on another screen.
    CursorPosition {
        x: f32,
        y: f32,
        visible: bool,
    },
    /// Text that was copied on the sending side, for the other side's clipboard.
    Clipboard {
        text: String,
    },
    /// The viewer wants Ctrl+Alt+Del pressed on the host. Windows does not
    /// take it as ordinary keys.
    SecureAttention,
    /// How the host's side of the video is doing.
    HostStats(HostStats),
    /// The size of the viewer's window in pixels, so the host sends video
    /// no larger than it is shown. Sent only to hosts at
    /// [`WINDOW_SIZE_SINCE`] or later: older ones end the session on a
    /// message they do not know.
    WindowSize {
        width: u32,
        height: u32,
    },
}

/// The first host version that takes [`ControlMessage::WindowSize`].
pub const WINDOW_SIZE_SINCE: (u64, u64, u64) = (0, 7, 0);

/// The first viewer version that understands parity datagrams (see
/// [`crate::video`]). Older viewers would take them for chunks of video.
pub const PARITY_SINCE: (u64, u64, u64) = (0, 8, 0);

/// Whether `version` (such as `0.7.0`, or `0.7.0-dev`) is `min` or later.
/// A version that does not read as one is not.
pub fn version_at_least(version: &str, min: (u64, u64, u64)) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) => {
            (major, minor, patch) >= min
        }
        _ => false,
    }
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
                app_version,
            } => {
                out.push(0);
                out.extend_from_slice(&protocol_version.to_le_bytes());
                put_str(&mut out, name);
                out.push(*pair as u8);
                put_str(&mut out, app_version);
            }
            ControlMessage::Welcome {
                screens,
                current,
                app_version,
                os,
            } => {
                out.push(1);
                out.extend_from_slice(&(screens.len() as u32).to_le_bytes());
                for screen in screens {
                    put_str(&mut out, &screen.name);
                    out.extend_from_slice(&screen.width.to_le_bytes());
                    out.extend_from_slice(&screen.height.to_le_bytes());
                    out.push(screen.primary as u8);
                }
                out.extend_from_slice(&current.to_le_bytes());
                put_str(&mut out, app_version);
                put_str(&mut out, os);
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
            ControlMessage::SelectScreen { index } => {
                out.push(8);
                out.extend_from_slice(&index.to_le_bytes());
            }
            ControlMessage::ScreenChanged { index, first_frame } => {
                out.push(9);
                out.extend_from_slice(&index.to_le_bytes());
                out.extend_from_slice(&first_frame.to_le_bytes());
            }
            ControlMessage::CursorShape(image) => {
                out.push(10);
                for value in [image.width, image.height, image.hot_x, image.hot_y] {
                    out.extend_from_slice(&value.to_le_bytes());
                }
                put_bytes(&mut out, &image.rgba);
            }
            ControlMessage::CursorPosition { x, y, visible } => {
                out.push(11);
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
                out.push(*visible as u8);
            }
            ControlMessage::Clipboard { text } => {
                out.push(12);
                put_str(&mut out, text);
            }
            ControlMessage::SecureAttention => out.push(13),
            ControlMessage::HostStats(stats) => {
                out.push(14);
                out.extend_from_slice(&stats.fps.to_le_bytes());
                out.extend_from_slice(&stats.encode_ms.to_le_bytes());
                out.extend_from_slice(&stats.bits_per_second.to_le_bytes());
                put_str(&mut out, &stats.encoder);
            }
            ControlMessage::WindowSize { width, height } => {
                out.push(15);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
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
                // Viewers before protocol 5 do not send it.
                app_version: if r.0.is_empty() {
                    String::new()
                } else {
                    r.string()?
                },
            },
            1 => {
                let count = r.u32()?;
                // Each screen takes at least 13 bytes, which bounds the count.
                ensure!(count as usize <= r.0.len() / 13, "too many screens");
                let mut screens = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    screens.push(ScreenInfo {
                        name: r.string()?,
                        width: r.u32()?,
                        height: r.u32()?,
                        primary: r.bool()?,
                    });
                }
                let current = r.u32()?;
                ensure!(
                    (current as usize) < screens.len(),
                    "the current screen {current} is not in the list"
                );
                ControlMessage::Welcome {
                    screens,
                    current,
                    app_version: r.string()?,
                    os: r.string()?,
                }
            }
            2 => ControlMessage::Rejected {
                reason: r.string()?,
            },
            3 => ControlMessage::Input(read_input(&mut r)?),
            4 => ControlMessage::RequestKeyframe,
            5 => ControlMessage::NeedPairing,
            6 => ControlMessage::Pake(r.bytes()?),
            7 => ControlMessage::Proof(r.bytes()?),
            8 => ControlMessage::SelectScreen { index: r.u32()? },
            9 => ControlMessage::ScreenChanged {
                index: r.u32()?,
                first_frame: r.u32()?,
            },
            10 => {
                let (width, height) = (r.u16()?, r.u16()?);
                let (hot_x, hot_y) = (r.u16()?, r.u16()?);
                let rgba = r.bytes()?;
                ensure!(
                    width <= MAX_CURSOR_SIZE && height <= MAX_CURSOR_SIZE,
                    "cursor image of {width}x{height} is too big"
                );
                ensure!(
                    rgba.len() == width as usize * height as usize * 4,
                    "cursor image has the wrong number of bytes"
                );
                ensure!(
                    hot_x < width.max(1) && hot_y < height.max(1),
                    "cursor hot spot is outside the image"
                );
                ControlMessage::CursorShape(CursorImage {
                    width,
                    height,
                    hot_x,
                    hot_y,
                    rgba,
                })
            }
            11 => ControlMessage::CursorPosition {
                x: r.finite_f32()?,
                y: r.finite_f32()?,
                visible: r.bool()?,
            },
            12 => ControlMessage::Clipboard { text: r.string()? },
            13 => ControlMessage::SecureAttention,
            14 => {
                let (fps, encode_ms) = (r.f32()?, r.f32()?);
                ensure!(
                    fps.is_finite() && fps >= 0.0 && encode_ms.is_finite() && encode_ms >= 0.0,
                    "host stats of {fps} fps and {encode_ms} ms are out of range"
                );
                ControlMessage::HostStats(HostStats {
                    fps,
                    encode_ms,
                    bits_per_second: r.u64()?,
                    encoder: r.string()?,
                })
            }
            15 => ControlMessage::WindowSize {
                width: r.u32()?,
                height: r.u32()?,
            },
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
            x: r.finite_f32()?,
            y: r.finite_f32()?,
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
            dx: r.finite_f32()?,
            dy: r.finite_f32()?,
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

    fn u64(&mut self) -> anyhow::Result<u64> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    fn f32(&mut self) -> anyhow::Result<f32> {
        Ok(f32::from_le_bytes(self.take()?))
    }

    /// A float that is a real number: NaN or infinity would reach the
    /// mouse and the screen maths.
    fn finite_f32(&mut self) -> anyhow::Result<f32> {
        let value = self.f32()?;
        ensure!(
            value.is_finite(),
            "{value} is not a number a message can carry"
        );
        Ok(value)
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
    fn a_window_size_reads_back() {
        round_trip(ControlMessage::WindowSize {
            width: 2560,
            height: 1369,
        });
    }

    #[test]
    fn only_hosts_from_0_7_get_the_window_size() {
        assert!(version_at_least("0.7.0", WINDOW_SIZE_SINCE));
        assert!(version_at_least("0.7.0-dev", WINDOW_SIZE_SINCE));
        assert!(version_at_least("0.10.2", WINDOW_SIZE_SINCE));
        assert!(version_at_least("1.0.0", WINDOW_SIZE_SINCE));
        assert!(!version_at_least("0.6.9", WINDOW_SIZE_SINCE));
        assert!(!version_at_least("0.6", WINDOW_SIZE_SINCE));
        assert!(!version_at_least("", WINDOW_SIZE_SINCE));
        assert!(!version_at_least("seven", WINDOW_SIZE_SINCE));
    }

    #[test]
    fn every_message_reads_back_as_it_was_written() {
        round_trip(ControlMessage::Hello {
            protocol_version: 2,
            name: "laptop".into(),
            pair: true,
            app_version: "0.3.0".into(),
        });
        round_trip(ControlMessage::NeedPairing);
        round_trip(ControlMessage::Pake(vec![1, 2, 3]));
        round_trip(ControlMessage::Proof(vec![0; 32]));
        round_trip(ControlMessage::Welcome {
            screens: vec![
                ScreenInfo {
                    name: r"\\.\DISPLAY1".into(),
                    width: 3840,
                    height: 2160,
                    primary: true,
                },
                ScreenInfo {
                    name: "side".into(),
                    width: 1920,
                    height: 1200,
                    primary: false,
                },
            ],
            current: 1,
            app_version: "0.3.0".into(),
            os: "macos".into(),
        });
        round_trip(ControlMessage::SelectScreen { index: 1 });
        round_trip(ControlMessage::ScreenChanged {
            index: 0,
            first_frame: 1234,
        });
        round_trip(ControlMessage::CursorShape(CursorImage {
            width: 2,
            height: 1,
            hot_x: 1,
            hot_y: 0,
            rgba: vec![1, 2, 3, 4, 5, 6, 7, 8],
        }));
        round_trip(ControlMessage::CursorPosition {
            x: 0.5,
            y: 0.75,
            visible: false,
        });
        round_trip(ControlMessage::Clipboard {
            text: "copied ✂ text".into(),
        });
        round_trip(ControlMessage::SecureAttention);
        round_trip(ControlMessage::HostStats(HostStats {
            fps: 59.5,
            encode_ms: 4.25,
            bits_per_second: 14_500_000,
            encoder: "DXGI and Media Foundation".into(),
        }));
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
    fn host_stats_that_are_not_numbers_are_refused() {
        for fps in [f32::NAN, f32::INFINITY, -1.0] {
            let message = ControlMessage::HostStats(HostStats {
                fps,
                encode_ms: 1.0,
                bits_per_second: 0,
                encoder: String::new(),
            });
            assert!(ControlMessage::decode(&message.encode()[4..]).is_err());
        }
    }

    #[test]
    fn positions_and_scrolls_that_are_not_numbers_are_refused() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let messages = [
                ControlMessage::Input(InputEvent::MouseMove { x: bad, y: 0.5 }),
                ControlMessage::Input(InputEvent::MouseMove { x: 0.5, y: bad }),
                ControlMessage::Input(InputEvent::Scroll { dx: bad, dy: 1.0 }),
                ControlMessage::Input(InputEvent::Scroll { dx: 1.0, dy: bad }),
                ControlMessage::CursorPosition {
                    x: bad,
                    y: 0.5,
                    visible: true,
                },
                ControlMessage::CursorPosition {
                    x: 0.5,
                    y: bad,
                    visible: true,
                },
            ];
            for message in messages {
                assert!(
                    ControlMessage::decode(&message.encode()[4..]).is_err(),
                    "{message:?} was accepted"
                );
            }
        }
    }

    #[test]
    fn a_hello_from_an_older_viewer_reads_with_no_app_version() {
        // Protocol 4's Hello: no app version at the end.
        let mut old = vec![0];
        old.extend_from_slice(&4u32.to_le_bytes());
        old.extend_from_slice(&6u32.to_le_bytes());
        old.extend_from_slice(b"laptop");
        old.push(0);
        assert_eq!(
            ControlMessage::decode(&old).unwrap(),
            ControlMessage::Hello {
                protocol_version: 4,
                name: "laptop".into(),
                pair: false,
                app_version: String::new(),
            }
        );
    }

    #[test]
    fn cut_short_or_padded_messages_are_errors() {
        let bytes = ControlMessage::SelectScreen { index: 7 }.encode();
        assert!(ControlMessage::decode(&bytes[4..bytes.len() - 1]).is_err());
        let mut padded = bytes[4..].to_vec();
        padded.push(0);
        assert!(ControlMessage::decode(&padded).is_err());
        assert!(ControlMessage::decode(&[99]).is_err());
    }

    #[test]
    fn welcome_must_name_a_screen_in_its_list() {
        let bytes = ControlMessage::Welcome {
            screens: vec![],
            current: 0,
            app_version: String::new(),
            os: String::new(),
        }
        .encode();
        assert!(ControlMessage::decode(&bytes[4..]).is_err());
    }

    #[test]
    fn cursor_images_must_match_their_size() {
        let image = CursorImage {
            width: 2,
            height: 2,
            hot_x: 0,
            hot_y: 0,
            rgba: vec![0; 15],
        };
        let bytes = ControlMessage::CursorShape(image.clone()).encode();
        assert!(ControlMessage::decode(&bytes[4..]).is_err());
        let off_image = CursorImage {
            hot_x: 2,
            rgba: vec![0; 16],
            ..image
        };
        let bytes = ControlMessage::CursorShape(off_image).encode();
        assert!(ControlMessage::decode(&bytes[4..]).is_err());
    }

    #[test]
    fn lengths_of_zero_or_over_the_limit_are_refused() {
        assert!(decode_len(0u32.to_le_bytes()).is_err());
        assert!(decode_len((MAX_MESSAGE_LEN as u32 + 1).to_le_bytes()).is_err());
        assert_eq!(decode_len(5u32.to_le_bytes()).unwrap(), 5);
    }
}

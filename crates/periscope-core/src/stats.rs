//! Frame rate, bitrate and timings for one session. The host measures its
//! side and sends it as `HostStats`; the viewer adds its own and shows both.

use std::time::Duration;

use crate::wire::HostStats;

/// How often both ends work out their numbers.
pub const PERIOD: Duration = Duration::from_secs(1);

/// Running totals of frames, their bytes, and the time spent on them, as
/// encoding or decoding.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Totals {
    pub frames: u64,
    pub bytes: u64,
    pub busy: Duration,
}

impl Totals {
    pub fn add(&mut self, bytes: usize, busy: Duration) {
        self.frames += 1;
        self.bytes += bytes as u64;
        self.busy += busy;
    }

    /// The rates from `earlier` to these totals, which came `elapsed` later.
    pub fn rates_since(&self, earlier: &Totals, elapsed: Duration) -> Rates {
        let frames = self.frames.saturating_sub(earlier.frames);
        let bytes = self.bytes.saturating_sub(earlier.bytes);
        let busy = self.busy.saturating_sub(earlier.busy);
        let secs = elapsed.as_secs_f64();
        if secs <= 0.0 {
            return Rates::default();
        }
        Rates {
            fps: (frames as f64 / secs) as f32,
            bits_per_second: (bytes as f64 * 8.0 / secs) as u64,
            busy_per_frame: if frames == 0 {
                Duration::ZERO
            } else {
                busy / frames as u32
            },
        }
    }
}

/// What [`Totals::rates_since`] works out.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Rates {
    pub fps: f32,
    pub bits_per_second: u64,
    /// The mean time spent on one frame.
    pub busy_per_frame: Duration,
}

/// Everything the viewer knows about the session's video, for the window
/// title, the overlay and the list.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerStats {
    pub width: u32,
    pub height: u32,
    /// Which decoder the viewer uses, such as `OpenH264`.
    pub decoder: String,
    /// Frames decoded each second, and the time each took.
    pub fps: f32,
    pub decode: Duration,
    /// What arrived from the network each second, video headers included.
    pub received_bits_per_second: u64,
    pub round_trip: Duration,
    /// Keyframes asked for since the session started: one each time video
    /// was lost.
    pub keyframes_asked: u64,
    /// Lost pieces of video rebuilt from parity since the session started:
    /// each one is a keyframe not needed.
    pub rebuilt: u64,
    /// The host's own numbers, once it has sent them.
    pub host: Option<HostStats>,
}

impl ViewerStats {
    /// The three numbers that matter most: frame rate, bitrate and round trip.
    pub fn summary(&self) -> [String; 3] {
        [
            format!("{:.1} fps", self.fps),
            bitrate(self.received_bits_per_second),
            milliseconds(self.round_trip),
        ]
    }

    /// A line for a log every few seconds.
    pub fn log_line(&self) -> String {
        let mut line = format!(
            "{}x{}: {:.1} fps, decode {}, {}, round trip {}",
            self.width,
            self.height,
            self.fps,
            milliseconds(self.decode),
            bitrate(self.received_bits_per_second),
            milliseconds(self.round_trip),
        );
        if self.keyframes_asked > 0 || self.rebuilt > 0 {
            line += &format!(
                ", lost video {} times, repaired {}",
                self.keyframes_asked, self.rebuilt
            );
        }
        if let Some(host) = &self.host {
            line += &format!(
                "; host {:.1} fps, encode {}",
                host.fps,
                milliseconds(Duration::from_secs_f32(host.encode_ms / 1000.0))
            );
        }
        line
    }

    /// Labelled rows for the overlay.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let host = self.host.as_ref();
        let size = if self.width == 0 {
            "waiting for video".to_string()
        } else {
            format!("{}x{}", self.width, self.height)
        };
        let mut rows = vec![
            ("Video", size),
            (
                "Frame rate",
                match host {
                    Some(host) => format!("host {:.1}, shown {:.1}", host.fps, self.fps),
                    None => format!("{:.1}", self.fps),
                },
            ),
            (
                "Bitrate",
                match host {
                    Some(host) => format!(
                        "{} (host sent {})",
                        bitrate(self.received_bits_per_second),
                        bitrate(host.bits_per_second)
                    ),
                    None => bitrate(self.received_bits_per_second),
                },
            ),
            (
                "Encode / decode",
                format!(
                    "{} / {}",
                    host.map_or("-".to_string(), |h| milliseconds(Duration::from_secs_f32(
                        h.encode_ms / 1000.0
                    ))),
                    milliseconds(self.decode)
                ),
            ),
            ("Round trip", milliseconds(self.round_trip)),
            ("Keyframes asked", self.keyframes_asked.to_string()),
            ("Losses repaired", self.rebuilt.to_string()),
        ];
        if let Some(host) = host {
            rows.push(("Encoder", host.encoder.clone()));
        }
        if !self.decoder.is_empty() {
            rows.push(("Decoder", self.decoder.clone()));
        }
        rows
    }
}

/// `14.2 Mbit/s`, or `850 kbit/s` below one megabit.
pub fn bitrate(bits_per_second: u64) -> String {
    if bits_per_second >= 1_000_000 {
        format!("{:.1} Mbit/s", bits_per_second as f64 / 1e6)
    } else {
        format!("{} kbit/s", bits_per_second / 1000)
    }
}

/// `0.4 ms` below ten milliseconds, where the tenths matter, else `23 ms`.
pub fn milliseconds(duration: Duration) -> String {
    let ms = duration.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(host: Option<HostStats>) -> ViewerStats {
        ViewerStats {
            width: 2560,
            height: 1440,
            decoder: "OpenH264".into(),
            fps: 59.84,
            decode: Duration::from_micros(1800),
            received_bits_per_second: 14_230_000,
            round_trip: Duration::from_micros(420),
            keyframes_asked: 2,
            rebuilt: 5,
            host,
        }
    }

    #[test]
    fn rates_count_only_what_came_since_the_earlier_totals() {
        let mut totals = Totals::default();
        totals.add(1000, Duration::from_millis(4));
        let earlier = totals;
        totals.add(250_000, Duration::from_millis(3));
        totals.add(250_000, Duration::from_millis(5));
        let rates = totals.rates_since(&earlier, Duration::from_millis(500));
        assert_eq!(rates.fps, 4.0);
        assert_eq!(rates.bits_per_second, 8_000_000);
        assert_eq!(rates.busy_per_frame, Duration::from_millis(4));
    }

    #[test]
    fn rates_of_a_still_screen_are_zero() {
        let totals = Totals {
            frames: 9,
            bytes: 900,
            busy: Duration::from_millis(9),
        };
        assert_eq!(
            totals.rates_since(&totals, Duration::from_secs(1)),
            Rates::default()
        );
        assert_eq!(
            totals.rates_since(&Totals::default(), Duration::ZERO),
            Rates::default()
        );
    }

    #[test]
    fn bitrates_switch_to_kilobits_below_a_megabit() {
        assert_eq!(bitrate(14_230_000), "14.2 Mbit/s");
        assert_eq!(bitrate(1_000_000), "1.0 Mbit/s");
        assert_eq!(bitrate(850_400), "850 kbit/s");
        assert_eq!(bitrate(0), "0 kbit/s");
    }

    #[test]
    fn short_times_keep_their_tenths() {
        assert_eq!(milliseconds(Duration::from_micros(420)), "0.4 ms");
        assert_eq!(milliseconds(Duration::from_micros(9_940)), "9.9 ms");
        assert_eq!(milliseconds(Duration::from_micros(23_400)), "23 ms");
    }

    #[test]
    fn summary_is_frame_rate_bitrate_and_round_trip() {
        assert_eq!(
            viewer(None).summary(),
            ["59.8 fps", "14.2 Mbit/s", "0.4 ms"].map(String::from)
        );
    }

    #[test]
    fn rows_show_the_host_side_once_it_has_arrived() {
        let without = viewer(None).rows();
        assert!(without.contains(&("Encode / decode", "- / 1.8 ms".into())));
        assert!(!without.iter().any(|(label, _)| *label == "Encoder"));

        let with = viewer(Some(HostStats {
            fps: 60.0,
            encode_ms: 4.1,
            bits_per_second: 14_500_000,
            encoder: "Media Foundation".into(),
        }))
        .rows();
        assert!(with.contains(&("Frame rate", "host 60.0, shown 59.8".into())));
        assert!(with.contains(&("Bitrate", "14.2 Mbit/s (host sent 14.5 Mbit/s)".into())));
        assert!(with.contains(&("Encode / decode", "4.1 ms / 1.8 ms".into())));
        assert!(with.contains(&("Encoder", "Media Foundation".into())));
    }

    #[test]
    fn the_log_line_adds_the_host_side_when_there_is_one() {
        assert_eq!(
            viewer(None).log_line(),
            "2560x1440: 59.8 fps, decode 1.8 ms, 14.2 Mbit/s, round trip 0.4 ms, lost video 2 times, repaired 5"
        );
        let host = HostStats {
            fps: 60.0,
            encode_ms: 4.1,
            bits_per_second: 0,
            encoder: String::new(),
        };
        assert!(
            viewer(Some(host))
                .log_line()
                .ends_with("; host 60.0 fps, encode 4.1 ms")
        );
    }

    #[test]
    fn rows_say_when_no_video_has_come_yet() {
        let mut stats = viewer(None);
        stats.width = 0;
        stats.height = 0;
        assert_eq!(stats.rows()[0], ("Video", "waiting for video".into()));
    }
}

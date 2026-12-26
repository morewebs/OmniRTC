//! Turning what was sent and what arrived into numbers.

use std::collections::{HashMap, HashSet};

use omnirtc_core::red;
use str0m::rtp::RtpHeader;

use super::media::{self, Part};
use crate::protect;

/// A voice frame arriving later than this after it was spoken is not heard.
pub const PLAYOUT_US: u64 = 700_000;
/// A picture that stands this long is frozen.
const FROZEN_US: u64 = 500_000;

/// An RTP packet as one end saw it, before encryption or after decryption.
pub(crate) struct Tapped {
    pub sent: bool,
    pub pt: u8,
    pub ssrc: u32,
    pub seq: u16,
    pub padding: usize,
    pub payload: Vec<u8>,
    /// The whole packet of one sent, for a receiver that works on bytes.
    pub raw: Vec<u8>,
}

impl Tapped {
    /// `packet` is the whole packet as sent.
    pub fn new(sent: bool, header: &RtpHeader, packet: &[u8]) -> Self {
        let mut payload = packet[header.header_len.min(packet.len())..].to_vec();
        let mut padding = 0;
        if header.has_padding {
            padding = usize::from(payload.last().copied().unwrap_or(0)).min(payload.len());
            payload.truncate(payload.len() - padding);
        }
        Tapped {
            sent,
            pt: *header.payload_type,
            ssrc: *header.ssrc,
            seq: header.sequence_number,
            padding,
            payload,
            raw: packet.to_vec(),
        }
    }

    /// `payload` is already without header and padding.
    pub fn received(header: &RtpHeader, payload: &[u8]) -> Self {
        Tapped {
            sent: false,
            pt: *header.payload_type,
            ssrc: *header.ssrc,
            seq: header.sequence_number,
            padding: 0,
            payload: payload.to_vec(),
            raw: Vec::new(),
        }
    }
}

/// Something that only has to arrive once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unit {
    Voice(u32),
    Video(Part),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Media,
    Resend,
    Copy,
}

/// The frames of an Opus packet: the one it is, or those that share it (RFC 6716 3.2.5, lengths
/// that differ, each under 252 bytes, which is all the harness's frames ever are).
fn frames(packet: &[u8]) -> Vec<&[u8]> {
    // One frame: an ordinary packet, or one with padding (as the voice channel sends).
    if packet.len() < 2 || packet[0] & 3 != 3 || packet[1] & 0x40 != 0 {
        return vec![packet];
    }
    let count = usize::from(packet[1] & 0x3f);
    let (lengths, mut data) = packet[2..].split_at((count - 1).min(packet.len() - 2));
    let mut all = Vec::with_capacity(count);
    for &length in lengths {
        let (frame, rest) = data.split_at(usize::from(length).min(data.len()));
        all.push(frame);
        data = rest;
    }
    all.push(data);
    all
}

/// The negotiated payload types.
#[derive(Default)]
pub struct Types {
    pub opus: u8,
    pub red: u8,
    pub video: Vec<u8>,
    pub resend: Vec<u8>,
}

impl Types {
    /// The bytes of a packet that is video parity, or a resend of one.
    pub fn parity(&self, packet: &Tapped) -> usize {
        let inner = match packet.pt {
            protect::RED_PT => packet.payload.first(),
            protect::RED_RTX_PT => packet.payload.get(2),
            _ => None,
        };
        match inner {
            Some(&pt) if pt & 0x7f == protect::PARITY_PT => packet.payload.len(),
            _ => 0,
        }
    }

    /// What one packet carries, with the bytes each part costs. A new way of repairing is a new
    /// case here.
    pub fn units(&self, packet: &Tapped) -> Vec<(Unit, usize, Kind)> {
        let payload = &packet.payload;
        let video = |data: &[u8], kind| {
            media::about(data)
                .map(|about| (Unit::Video(about.part), data.len(), kind))
                .into_iter()
                .collect()
        };
        if packet.pt == protect::RED_PT {
            // Behind the wrapper's byte; parity has no picture of its own.
            payload
                .get(1..)
                .map_or(Vec::new(), |data| video(data, Kind::Media))
        } else if packet.pt == self.red {
            let blocks = red::parse(payload, 1 << 32, 0).unwrap_or_default();
            let count = blocks.len();
            let mut units = Vec::new();
            for (i, block) in blocks.iter().enumerate() {
                let (kind, extra) = match i + 1 == count {
                    true => (Kind::Media, 0),
                    false => (Kind::Copy, 4),
                };
                for frame in frames(&block.data) {
                    if let Some(n) = media::voice_number(frame) {
                        units.push((Unit::Voice(n), frame.len() + extra, kind));
                    }
                }
            }
            units
        } else if packet.pt == self.opus {
            frames(payload)
                .into_iter()
                .filter_map(|f| Some((Unit::Voice(media::voice_number(f)?), f.len(), Kind::Media)))
                .collect()
        } else if self.video.contains(&packet.pt) {
            video(payload, Kind::Media)
        } else if self.resend.contains(&packet.pt) && payload.len() > 2 {
            // The original sequence number comes first.
            video(&payload[2..], Kind::Resend)
        } else {
            Vec::new()
        }
    }
}

/// What crossed the link under test.
#[derive(Default)]
pub struct Ledger {
    sent: Vec<(Unit, usize, Kind)>,
    arrived: Vec<(Unit, Kind)>,
    padding: usize,
    parity: usize,
    probes: usize,
}

impl Ledger {
    pub fn sent(&mut self, types: &Types, packet: &Tapped) {
        self.padding += packet.padding;
        self.parity += types.parity(packet);
        self.sent.extend(types.units(packet));
    }

    /// Parity sent only to see whether the link carries more, which protects nothing.
    pub fn probe(&mut self, types: &Types, packet: &Tapped) {
        self.probes += types.parity(packet);
    }

    pub fn arrived(&mut self, types: &Types, packet: &Tapped) {
        let units = types.units(packet).into_iter();
        self.arrived
            .extend(units.map(|(unit, _, kind)| (unit, kind)));
    }

    /// Video parity bytes, sent ahead or on request, as a percent of the media sent.
    pub fn parity_pct(&self) -> f64 {
        self.of_media(self.parity)
    }

    /// Bytes sent to probe, as a percent of the media sent.
    pub fn probe_pct(&self) -> f64 {
        self.of_media(self.probes)
    }

    fn of_media(&self, bytes: usize) -> f64 {
        let media: usize = self
            .sent
            .iter()
            .filter(|s| s.2 == Kind::Media)
            .map(|s| s.1)
            .sum();
        100.0 * bytes as f64 / media.max(1) as f64
    }

    /// Resent, redundant and needless bytes, each as a percent of the media sent. A repair is
    /// needless if what it carries arrived anyway, first time round or by another repair.
    pub fn overhead(&self) -> (f64, f64, f64) {
        let original: HashSet<Unit> = self
            .arrived
            .iter()
            .filter(|(_, kind)| *kind == Kind::Media)
            .map(|(unit, _)| *unit)
            .collect();
        let mut first_repair = HashMap::new();
        for &(unit, kind) in &self.arrived {
            if kind != Kind::Media {
                first_repair.entry(unit).or_insert(kind);
            }
        }
        let (mut media, mut resent, mut redundant, mut needless) = (0, 0, self.padding, 0);
        let mut useful = HashSet::new();
        for &(unit, bytes, kind) in &self.sent {
            match kind {
                Kind::Media => {
                    media += bytes;
                    continue;
                }
                Kind::Resend => resent += bytes,
                Kind::Copy => redundant += bytes,
            }
            // One repair of the kind that got there first was needed, if the original never came.
            let needed = !original.contains(&unit)
                && first_repair.get(&unit) == Some(&kind)
                && useful.insert(unit);
            let lost_altogether = !original.contains(&unit) && !first_repair.contains_key(&unit);
            if !needed && !lost_altogether {
                needless += bytes;
            }
        }
        let share = |bytes: usize| 100.0 * bytes as f64 / media.max(1) as f64;
        (share(resent), share(redundant), share(needless))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Video {
    pub fps: f64,
    /// Share of the frames shown that came from the large layer.
    pub high_pct: f64,
    pub frozen_pct: f64,
    /// Longest wait for a new picture.
    pub gap_s: f64,
}

impl Video {
    pub fn new(shown: &[(u64, u8, u8)], source: u8, from: u64, to: u64) -> Self {
        let frames: Vec<(u64, u8)> = shown
            .iter()
            .filter(|f| f.1 == source && (from..to).contains(&f.0))
            .map(|f| (f.0, f.2))
            .collect();
        let mut frozen = 0;
        let mut last = from;
        let mut gap = 0;
        for at in frames.iter().map(|f| f.0).chain([to]) {
            if at - last > FROZEN_US {
                frozen += at - last;
            }
            gap = gap.max(at - last);
            last = at;
        }
        let high = frames.iter().filter(|f| f.1 == 2).count();
        Video {
            fps: frames.len() as f64 * 1e6 / (to - from) as f64,
            high_pct: 100.0 * high as f64 / frames.len().max(1) as f64,
            frozen_pct: 100.0 * frozen as f64 / (to - from) as f64,
            gap_s: gap as f64 / 1e6,
        }
    }
}

/// Share of frames that arrived within `deadline_us` of being spoken.
pub fn within(spoken: &[(u32, u64)], arrived: &HashMap<u32, u64>, deadline_us: u64) -> f64 {
    let soon = spoken
        .iter()
        .filter(|(n, at)| arrived.get(n).is_some_and(|a| a - at <= deadline_us))
        .count();
    100.0 * soon as f64 / spoken.len().max(1) as f64
}

/// `(heard percent, longest silence ms, 95th percentile delay ms)` of the frames `spoken`, a
/// frame every 20 ms, given when each first arrived.
pub fn voice(
    spoken: &[(u32, u64)],
    arrived: &HashMap<u32, u64>,
    playout_us: u64,
) -> (f64, u64, u64) {
    let (mut heard, mut silence, mut longest) = (0usize, 0u64, 0u64);
    let mut delays = Vec::new();
    for &(n, at) in spoken {
        let delay = arrived.get(&n).map(|a| a.saturating_sub(at));
        delays.extend(delay);
        if delay.is_some_and(|d| d <= playout_us) {
            heard += 1;
            silence = 0;
        } else {
            silence += 20;
            longest = longest.max(silence);
        }
    }
    delays.sort_unstable();
    let p95 = delays.get(delays.len() * 95 / 100).copied().unwrap_or(0);
    (
        100.0 * heard as f64 / spoken.len().max(1) as f64,
        longest,
        p95 / 1_000,
    )
}

#[derive(Debug, Clone, Default)]
pub struct Score {
    pub heard_pct: f64,
    /// Heard with a playout delay of 300 ms, which a browser's own buffer can reach.
    pub soon_pct: f64,
    pub silence_ms: u64,
    pub p95_ms: u64,
    /// `None` where the speaker is on the bad network: only voice is published then.
    pub camera: Option<Video>,
    pub screen: Option<Video>,
    /// Mean of the server's estimate of the listener's downlink, and of its ratio to the link's
    /// rate where the link has one.
    pub estimate_kbps: Option<f64>,
    pub estimate_ratio: Option<f64>,
    pub resent_pct: f64,
    pub redundant_pct: f64,
    pub needless_pct: f64,
    /// From the network returning (or changing) to voice heard again.
    pub back_ms: Option<u64>,
    /// From the last change of the profile to the first whole second in which camera and screen
    /// were shown in their large layers again.
    pub large_again_ms: Option<u64>,
    /// From the network changing to the publisher being asked for a keyframe.
    pub asked_ms: Option<u64>,
    /// Two different things sent under one sequence number, or a packet rebuilt from parity
    /// that differs from the one sent: always a bug.
    pub conflicts: usize,
    /// Packets the listener got back from parity, each equal to the one sent.
    pub rebuilt: usize,
    pub parity_pct: f64,
    pub probe_pct: f64,
    /// Share of base-layer video frames that could not be shown without asking again.
    pub base_wait_pct: Option<f64>,
    /// 95th percentile of capture to screen, over the camera frames shown.
    pub cam_delay_ms: Option<u64>,
    /// `(heard percent, longest silence ms, p95 ms)` of every other person who talked.
    pub others: Vec<(f64, u64, u64)>,
    /// Frames that arrived from every other microphone, spoken into or not.
    pub arrived: Vec<usize>,
    /// Packets the server asked the speaker to send again, and the share of those requests that
    /// came before an answer to the one before could have.
    pub requests_per_s: f64,
    pub requests_early_pct: f64,
}

pub const CSV_HEADER: &str = "side,profile,seeds,heard_pct,silence_ms,p95_ms,cam_fps,cam_high_pct,\
cam_frozen_pct,screen_fps,screen_frozen_pct,estimate_kbps,estimate_ratio,resent_pct,\
redundant_pct,needless_pct,back_ms,conflicts,parity_pct,base_wait_pct,cam_delay_p95_ms";

pub fn table_header() -> String {
    format!(
        "{:4} {:12} {:>6} {:>7} {:>6} | {:>6} {:>5} {:>6} {:>6} {:>6} | {:>6} {:>5} | {:>6} {:>6} {:>6} | {:>6} | {:>6} {:>6} {:>6}",
        "side",
        "profile",
        "heard%",
        "silence",
        "p95ms",
        "camfps",
        "high%",
        "camfrz",
        "scrfps",
        "scrfrz",
        "estkbps",
        "/cap",
        "resnt%",
        "redun%",
        "needl%",
        "backms",
        "parit%",
        "wait%",
        "camp95"
    )
}

impl Score {
    pub fn mean(runs: &[Score]) -> Score {
        let n = runs.len().max(1) as f64;
        let mean = |f: fn(&Score) -> f64| runs.iter().map(f).sum::<f64>() / n;
        let present = |f: fn(&Score) -> Option<f64>| {
            let all: Vec<f64> = runs.iter().filter_map(f).collect();
            (!all.is_empty()).then(|| all.iter().sum::<f64>() / all.len() as f64)
        };
        let video = |f: fn(&Score) -> Option<Video>| {
            let all: Vec<Video> = runs.iter().filter_map(f).collect();
            let sum = |g: fn(&Video) -> f64| all.iter().map(g).sum::<f64>() / all.len() as f64;
            (!all.is_empty()).then(|| Video {
                fps: sum(|v| v.fps),
                high_pct: sum(|v| v.high_pct),
                frozen_pct: sum(|v| v.frozen_pct),
                gap_s: sum(|v| v.gap_s),
            })
        };
        Score {
            large_again_ms: None,
            heard_pct: mean(|r| r.heard_pct),
            soon_pct: mean(|r| r.soon_pct),
            silence_ms: runs.iter().map(|r| r.silence_ms).max().unwrap_or(0),
            p95_ms: (mean(|r| r.p95_ms as f64)) as u64,
            camera: video(|r| r.camera),
            screen: video(|r| r.screen),
            estimate_kbps: present(|r| r.estimate_kbps),
            estimate_ratio: present(|r| r.estimate_ratio),
            resent_pct: mean(|r| r.resent_pct),
            redundant_pct: mean(|r| r.redundant_pct),
            needless_pct: mean(|r| r.needless_pct),
            back_ms: runs.iter().filter_map(|r| r.back_ms).max(),
            asked_ms: runs.iter().filter_map(|r| r.asked_ms).max(),
            conflicts: runs.iter().map(|r| r.conflicts).sum(),
            rebuilt: runs.iter().map(|r| r.rebuilt).sum(),
            parity_pct: mean(|r| r.parity_pct),
            probe_pct: mean(|r| r.probe_pct),
            base_wait_pct: present(|r| r.base_wait_pct),
            cam_delay_ms: present(|r| r.cam_delay_ms.map(|ms| ms as f64)).map(|ms| ms as u64),
            others: Vec::new(),
            arrived: Vec::new(),
            requests_per_s: mean(|r| r.requests_per_s),
            requests_early_pct: mean(|r| r.requests_early_pct),
        }
    }

    /// The columns that may be missing: camera and screen (three and two), estimate, its ratio
    /// and the return time.
    fn columns(&self) -> ([String; 5], [String; 3]) {
        let number = |value: Option<f64>, places: usize| {
            value.map_or("-".into(), |v| format!("{v:.places$}"))
        };
        (
            [
                number(self.camera.map(|v| v.fps), 1),
                number(self.camera.map(|v| v.high_pct), 0),
                number(self.camera.map(|v| v.frozen_pct), 1),
                number(self.screen.map(|v| v.fps), 1),
                number(self.screen.map(|v| v.frozen_pct), 1),
            ],
            [
                number(self.estimate_kbps, 0),
                number(self.estimate_ratio, 2),
                self.back_ms.map_or("-".into(), |ms| ms.to_string()),
            ],
        )
    }

    fn parity_columns(&self) -> [String; 3] {
        [
            format!("{:.2}", self.parity_pct),
            self.base_wait_pct.map_or("-".into(), |v| format!("{v:.2}")),
            self.cam_delay_ms.map_or("-".into(), |v| v.to_string()),
        ]
    }

    pub fn table_row(&self, side: &str, profile: &str) -> String {
        let ([cam, high, cam_frozen, screen, screen_frozen], [estimate, ratio, back]) =
            self.columns();
        let [parity, wait, delay] = self.parity_columns();
        format!(
            "{side:4} {profile:12} {:6.1} {:7} {:6} | {cam:>6} {high:>5} {cam_frozen:>6} {screen:>6} {screen_frozen:>6} | {estimate:>7} {ratio:>5} | {:6.1} {:6.1} {:6.1} | {back:>6} | {parity:>6} {wait:>6} {delay:>6}",
            self.heard_pct,
            self.silence_ms,
            self.p95_ms,
            self.resent_pct,
            self.redundant_pct,
            self.needless_pct,
        )
    }

    pub fn csv(&self, side: &str, profile: &str, seeds: u64) -> String {
        let ([cam, high, cam_frozen, screen, screen_frozen], [estimate, ratio, back]) =
            self.columns();
        let [parity, wait, delay] = self.parity_columns();
        format!(
            "{side},{profile},{seeds},{:.2},{},{},{cam},{high},{cam_frozen},{screen},{screen_frozen},{estimate},{ratio},{:.2},{:.2},{:.2},{back},{},{parity},{wait},{delay}",
            self.heard_pct,
            self.silence_ms,
            self.p95_ms,
            self.resent_pct,
            self.redundant_pct,
            self.needless_pct,
            self.conflicts,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repair_is_needless_only_if_the_data_came_some_other_way() {
        let unit = Unit::Voice;
        let mut ledger = Ledger::default();
        // 1 arrives and so does a copy of it; 2 is lost and its first copy saves it, a second
        // is spare; 3 is lost with every repair; 4 is late, after its resend.
        for n in 1..=4 {
            ledger.sent.push((unit(n), 100, Kind::Media));
        }
        ledger.sent.push((unit(1), 10, Kind::Copy));
        ledger.sent.push((unit(2), 10, Kind::Copy));
        ledger.sent.push((unit(2), 10, Kind::Copy));
        ledger.sent.push((unit(3), 100, Kind::Resend));
        ledger.sent.push((unit(4), 100, Kind::Resend));
        ledger.arrived = vec![
            (unit(1), Kind::Media),
            (unit(1), Kind::Copy),
            (unit(2), Kind::Copy),
            (unit(4), Kind::Resend),
            (unit(4), Kind::Media),
        ];
        let (resent, redundant, needless) = ledger.overhead();
        assert_eq!((resent, redundant, needless), (50.0, 7.5, 30.0));
    }

    #[test]
    fn silence_and_lateness_are_counted_in_frames() {
        let spoken: Vec<(u32, u64)> = (0..100).map(|n| (n, u64::from(n) * 20_000)).collect();
        // Frames 10..15 never come, 20..22 come too late to be played.
        let arrived = spoken
            .iter()
            .filter(|(n, _)| !(10..15).contains(n))
            .map(|&(n, at)| {
                let late = (20..22).contains(&n);
                (n, at + if late { PLAYOUT_US + 1 } else { 80_000 })
            })
            .collect();
        assert_eq!(voice(&spoken, &arrived, PLAYOUT_US), (93.0, 100, 80));
    }

    #[test]
    fn a_picture_that_stands_is_frozen() {
        // Ten frames a second for 10 s, with nothing from 4 s to 6 s.
        let shown: Vec<(u64, u8, u8)> = (0..100u64)
            .filter(|n| !(40..60).contains(n))
            .map(|n| (n * 100_000, 1, 2))
            .collect();
        let video = Video::new(&shown, 1, 0, 10_000_000);
        assert_eq!((video.fps, video.high_pct), (8.0, 100.0));
        assert!(
            (video.frozen_pct - 21.0).abs() < 0.01,
            "{}",
            video.frozen_pct
        );
    }
}

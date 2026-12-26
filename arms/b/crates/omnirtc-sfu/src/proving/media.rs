//! What a browser does with media: encoding what is published, and deciding what of the
//! received video can be shown. Every payload carries where it came from, so that what arrives
//! can be counted without trusting the numbers the server put on it.

use std::collections::{BTreeSet, HashMap};

use omnirtc_core::red::{self, Frame, History};

pub const CAMERA: u8 = 1;
pub const SCREEN: u8 = 2;
/// Marks our own payloads.
const MAGIC: u8 = 0x5a;
const PACKET: usize = 1_100;
const VOICE_BYTES: usize = 60;
/// VP8 descriptor and first payload byte, then what the frame is.
const HEADER: usize = 7;
const ABOUT: usize = 24;

/// The first byte of a 20 ms Opus packet with one frame (RFC 6716 3.1).
const TOC: u8 = 0x78;

pub fn voice_frame(n: u32) -> Vec<u8> {
    let mut data = vec![0; VOICE_BYTES];
    data[0] = TOC;
    data[1..5].copy_from_slice(&n.to_be_bytes());
    data[5] = MAGIC;
    data
}

pub fn voice_number(data: &[u8]) -> Option<u32> {
    // A packet of the voice channel: the frame sits between the padding length and the padding.
    let data = match data {
        [toc, 0x41, _, rest @ ..] if *toc == TOC | 3 => rest,
        _ => data,
    };
    // With or without the TOC byte, which a packet of several frames gives only once.
    let data = if data.first() == Some(&TOC) {
        &data[1..]
    } else {
        data
    };
    (data.get(4) == Some(&MAGIC)).then(|| u32::from_be_bytes([data[0], data[1], data[2], data[3]]))
}

/// `frame` as the client's voice channel sends it: the same sound with its repairs in the Opus
/// padding (RFC 6716 3.2.5), here empty but for the byte that opens them.
pub fn channel_packet(frame: &[u8]) -> Vec<u8> {
    let mut out = vec![frame[0] | 3, 0x41, 5];
    out.extend_from_slice(&frame[1..]);
    out.extend([0xF7, 0, 0, 0, 0]);
    out
}

/// The browser's redundant audio: each packet repeats the frame before it. The client's own
/// `redundancy` option repeats more of them.
pub struct Voice {
    history: History,
    /// How many frames back each repeated copy is.
    pub back: &'static [u64],
    /// Sends the voice channel's packets.
    pub channel: bool,
}

impl Default for Voice {
    fn default() -> Self {
        Voice {
            history: History::default(),
            back: &[1],
            channel: false,
        }
    }
}

impl Voice {
    /// `(timestamp, payload)` of frame `n`.
    pub fn packet(&mut self, opus: u8, n: u32) -> (u32, Vec<u8>) {
        let frame = Frame {
            seq: n.into(),
            timestamp: n.wrapping_mul(960),
            data: match self.channel {
                true => channel_packet(&voice_frame(n)),
                false => voice_frame(n),
            },
        };
        self.history.insert(frame.clone());
        (
            frame.timestamp,
            red::build(opus, &frame, &self.history, self.back),
        )
    }
}

/// One packet of one video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Part {
    pub source: u8,
    pub rank: u8,
    pub frame: u32,
    pub index: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct About {
    pub part: Part,
    pub count: u16,
    /// The frame this one cannot be decoded without; `None` for a keyframe.
    pub needs: Option<u32>,
    pub capture_us: u64,
    /// VP8 temporal layer.
    pub tid: u8,
}

pub fn about(payload: &[u8]) -> Option<About> {
    let at = payload.get(HEADER..HEADER + ABOUT)?;
    if at[0] != MAGIC {
        return None;
    }
    let word = |i: usize| u32::from_be_bytes([at[i], at[i + 1], at[i + 2], at[i + 3]]);
    let half = |i: usize| u16::from_be_bytes([at[i], at[i + 1]]);
    Some(About {
        part: Part {
            source: at[1],
            rank: at[2],
            frame: word(3),
            index: half(7),
        },
        count: half(9),
        needs: Some(word(11)).filter(|n| *n != u32::MAX),
        capture_us: u64::from(word(15)) << 32 | u64::from(word(19)),
        tid: payload[5] >> 6,
    })
}

/// One published video stream: a simulcast layer of the camera, or the screen.
pub struct Encoder {
    pub source: u8,
    pub rank: u8,
    fps: u64,
    frame_bytes: usize,
    /// Bytes of a keyframe.
    keyframe_bytes: usize,
    /// Temporal layer of each frame in the repeating pattern.
    pattern: &'static [u8],
    step: usize,
    frames: u32,
    picture: u16,
    tl0: u8,
    /// The newest frame of each temporal layer.
    newest: [Option<u32>; 3],
    pub keyframe_wanted: bool,
    pub next_us: u64,
}

impl Encoder {
    pub fn new(source: u8, rank: u8, bps: u64, fps: u64, pattern: &'static [u8]) -> Self {
        Encoder {
            source,
            rank,
            fps,
            frame_bytes: (bps / 8 / fps) as usize,
            // A screen's keyframe is a whole picture of text, many times what changes
            // between frames; a camera's is nearer to its other frames.
            keyframe_bytes: (bps / 8 / fps) as usize * if source == SCREEN { 15 } else { 4 },
            pattern,
            step: 0,
            frames: 0,
            picture: 0,
            tl0: 0,
            newest: [None; 3],
            keyframe_wanted: true,
            next_us: 0,
        }
    }

    pub fn set_cost(&mut self, bps: u64, keyframe_bytes: usize) {
        self.frame_bytes = (bps / 8 / self.fps) as usize;
        self.keyframe_bytes = keyframe_bytes;
    }

    /// The payloads of the next frame; the last one ends it.
    pub fn frame(&mut self, now_us: u64) -> Vec<Vec<u8>> {
        self.next_us = now_us + 1_000_000 / self.fps;
        let keyframe = std::mem::take(&mut self.keyframe_wanted);
        if keyframe {
            self.step = 0;
            self.newest = [None; 3];
        }
        let tid = self.pattern[self.step % self.pattern.len()];
        self.step += 1;
        let needs = if keyframe {
            None
        } else if tid == 0 {
            self.newest[0]
        } else {
            self.newest[..usize::from(tid)]
                .iter()
                .copied()
                .flatten()
                .max()
        };
        let frame = self.frames;
        self.frames += 1;
        self.newest[usize::from(tid)] = Some(frame);
        self.picture = (self.picture + 1) & 0x7fff;
        if tid == 0 {
            self.tl0 = self.tl0.wrapping_add(1);
        }
        let sync = tid > 0 && needs == self.newest[0];
        let size = if keyframe {
            self.keyframe_bytes
        } else {
            self.frame_bytes
        };
        let count = size.div_ceil(PACKET).max(1);
        (0..count)
            .map(|index| {
                let mut p = vec![
                    0x80 | if index == 0 { 0x10 } else { 0 },
                    0xe0,
                    0x80 | (self.picture >> 8) as u8,
                    self.picture as u8,
                    self.tl0,
                    (tid << 6) | if sync { 0x20 } else { 0 },
                    u8::from(!keyframe),
                    MAGIC,
                    self.source,
                    self.rank,
                ];
                p.extend(frame.to_be_bytes());
                p.extend((index as u16).to_be_bytes());
                p.extend((count as u16).to_be_bytes());
                p.extend(needs.unwrap_or(u32::MAX).to_be_bytes());
                p.extend(now_us.to_be_bytes());
                p.resize((size / count).max(HEADER + ABOUT), 0);
                p
            })
            .collect()
    }
}

/// `(source, rank, frame)`.
type Id = (u8, u8, u32);

#[derive(Default)]
struct Assembly {
    have: Vec<u16>,
    decoded: bool,
}

/// What a listener can show of the video it was sent.
#[derive(Default)]
pub struct Viewer {
    frames: HashMap<Id, Assembly>,
    /// Complete frames waiting for the one they refer to.
    waiting: HashMap<Id, Vec<(Id, u64)>>,
    /// Capture time of the frame on screen, per source.
    on_screen: HashMap<u8, u64>,
    /// `(when, source, rank)` of every frame shown.
    pub shown: Vec<(u64, u8, u8)>,
    /// `(when, source, capture to screen)` of the same frames.
    pub delays: Vec<(u64, u8, u64)>,
}

impl Viewer {
    /// Returns whether this packet let any frame be decoded.
    pub fn receive(&mut self, about: About, now_us: u64) -> bool {
        let part = about.part;
        let id = (part.source, part.rank, part.frame);
        let frame = self.frames.entry(id).or_default();
        if frame.have.contains(&part.index) {
            return false;
        }
        frame.have.push(part.index);
        if frame.have.len() < usize::from(about.count) {
            return false;
        }
        if let Some(needs) = about.needs {
            let needed = (part.source, part.rank, needs);
            if !self.frames.get(&needed).is_some_and(|f| f.decoded) {
                self.waiting
                    .entry(needed)
                    .or_default()
                    .push((id, about.capture_us));
                return false;
            }
        }
        // Oldest first: one late frame can unblock several, and all of them are shown.
        let mut ready = BTreeSet::from([(about.capture_us, id)]);
        while let Some((capture, id)) = ready.pop_first() {
            self.frames.entry(id).or_default().decoded = true;
            let newest = self.on_screen.entry(id.0).or_default();
            if capture >= *newest {
                *newest = capture;
                self.shown.push((now_us, id.0, id.1));
                self.delays
                    .push((now_us, id.0, now_us.saturating_sub(capture)));
            }
            let unblocked = self.waiting.remove(&id).unwrap_or_default();
            ready.extend(unblocked.into_iter().map(|(id, capture)| (capture, id)));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_shown_once_it_and_what_it_refers_to_are_whole() {
        let mut encoder = Encoder::new(CAMERA, 2, 600_000, 24, &[0, 1]);
        let frames: Vec<Vec<About>> = (0..5)
            .map(|n| {
                let payloads = encoder.frame(n * 40_000);
                payloads.iter().map(|p| about(p).unwrap()).collect()
            })
            .collect();
        let mut viewer = Viewer::default();
        let mut feed = |frame: &[About], at| {
            for &part in frame {
                viewer.receive(part, at);
            }
            viewer.shown.len()
        };
        assert_eq!(feed(&frames[0], 1), 1);
        // Frame 2 (base layer) is late: 3 and 4 wait for it, 1 does not need it.
        assert_eq!(feed(&frames[3], 2), 1);
        assert_eq!(feed(&frames[4], 3), 1);
        assert_eq!(feed(&frames[1], 4), 2);
        assert_eq!(feed(&frames[2], 5), 5);
    }
}

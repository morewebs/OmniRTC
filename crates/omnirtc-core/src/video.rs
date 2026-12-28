//! The parts of a video payload the forwarder needs: where keyframes start, which temporal
//! layer a packet belongs to, and VP8's picture counters; for AV1 only where keyframes start.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoInfo {
    pub frame_start: bool,
    pub keyframe: bool,
    /// VP8 temporal layer; 0 when the stream has none.
    pub tid: u8,
    /// This frame only references the base layer, so a receiver can step up here.
    pub layer_sync: bool,
    /// (byte position, value, is 15 bit) of VP8's picture id.
    pub picture_id: Option<(usize, u16, bool)>,
    /// (byte position, value) of VP8's TL0PICIDX.
    pub tl0: Option<(usize, u8)>,
}

pub fn parse_vp8(payload: &[u8]) -> Option<VideoInfo> {
    let first = *payload.first()?;
    let mut info = VideoInfo {
        frame_start: first & 0x10 != 0 && first & 0x07 == 0,
        ..Default::default()
    };
    let mut at = 1;
    if first & 0x80 != 0 {
        let flags = *payload.get(at)?;
        at += 1;
        if flags & 0x80 != 0 {
            let id = *payload.get(at)?;
            if id & 0x80 != 0 {
                let low = *payload.get(at + 1)?;
                info.picture_id = Some((at, u16::from_be_bytes([id & 0x7f, low]), true));
                at += 2;
            } else {
                info.picture_id = Some((at, u16::from(id), false));
                at += 1;
            }
        }
        if flags & 0x40 != 0 {
            info.tl0 = Some((at, *payload.get(at)?));
            at += 1;
        }
        if flags & 0x30 != 0 {
            let layer = *payload.get(at)?;
            if flags & 0x20 != 0 {
                info.tid = layer >> 6;
                info.layer_sync = layer & 0x20 != 0;
            }
            at += 1;
        }
    }
    info.keyframe = info.frame_start && payload.get(at).is_some_and(|byte| byte & 0x01 == 0);
    Some(info)
}

/// AV1's aggregation header (the RTP payload format, section 4.4): only where a new coded video
/// sequence, which begins with a keyframe, starts. Where other frames start it does not say, and
/// one layer is sent, so nothing else is needed; a frame ends with the marker.
pub fn parse_av1(payload: &[u8]) -> Option<VideoInfo> {
    let (&first, rest) = payload.split_first()?;
    if rest.is_empty() {
        return None;
    }
    // Z: the first element continues the packet before; N: the first of a new sequence.
    let begins = first & 0x88 == 0x08;
    Some(VideoInfo {
        frame_start: begins,
        keyframe: begins,
        ..VideoInfo::default()
    })
}

pub fn parse_h264(payload: &[u8]) -> Option<VideoInfo> {
    let kind = payload.first()? & 0x1f;
    let starts_picture = |nal: u8| matches!(nal & 0x1f, 5 | 7);
    let (frame_start, keyframe) = match kind {
        // STAP-A: the first aggregated unit is the parameter set of a keyframe.
        24 => (true, payload.get(3).is_some_and(|nal| starts_picture(*nal))),
        28 => {
            let header = *payload.get(1)?;
            (
                header & 0x80 != 0,
                header & 0x80 != 0 && starts_picture(header),
            )
        }
        _ => (true, starts_picture(kind)),
    };
    Some(VideoInfo {
        frame_start,
        keyframe,
        ..Default::default()
    })
}

/// Write new VP8 counters in place, keeping their width.
pub fn rewrite_vp8(payload: &mut [u8], info: &VideoInfo, picture_id: Option<u16>, tl0: Option<u8>) {
    if let (Some((at, _, wide)), Some(id)) = (info.picture_id, picture_id) {
        if wide {
            payload[at] = 0x80 | (id >> 8) as u8;
            payload[at + 1] = id as u8;
        } else {
            payload[at] = id as u8 & 0x7f;
        }
    }
    if let (Some((at, _)), Some(value)) = (info.tl0, tl0) {
        payload[at] = value;
    }
}

#[cfg(test)]
fn vp8_packet(start: bool, keyframe: bool, tid: u8, picture_id: u16, tl0: u8) -> Vec<u8> {
    let id = (picture_id & 0x7fff) | 0x8000;
    vec![
        0x80 | if start { 0x10 } else { 0 },
        0xe0,
        (id >> 8) as u8,
        id as u8,
        tl0,
        (tid << 6) | 0x20,
        u8::from(!keyframe),
        0xaa,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_where_an_av1_sequence_starts() {
        // A keyframe's first packet: N, two elements.
        let first = parse_av1(&[0x28, 0x0a, 0x0b]).unwrap();
        assert!(first.keyframe && first.frame_start && first.tid == 0);
        assert!(first.picture_id.is_none() && first.tl0.is_none());
        // Its later packets, and other frames.
        for header in [0x90, 0x50, 0x10, 0x00, 0x88] {
            assert!(!parse_av1(&[header, 0x0a]).unwrap().keyframe, "{header:#x}");
        }
        // Cut short.
        assert_eq!(parse_av1(&[]), None);
        assert_eq!(parse_av1(&[0x08]), None);
    }

    #[test]
    fn reads_and_rewrites_vp8_counters() {
        let mut packet = vp8_packet(true, true, 2, 300, 7);
        let info = parse_vp8(&packet).unwrap();
        assert!(info.frame_start && info.keyframe && info.layer_sync);
        assert_eq!(
            (info.tid, info.picture_id.unwrap().1, info.tl0.unwrap().1),
            (2, 300, 7)
        );
        rewrite_vp8(&mut packet, &info, Some(301), Some(8));
        let info = parse_vp8(&packet).unwrap();
        assert_eq!((info.picture_id.unwrap().1, info.tl0.unwrap().1), (301, 8));
        assert!(
            !parse_vp8(&vp8_packet(true, false, 0, 1, 1))
                .unwrap()
                .keyframe
        );
    }
}

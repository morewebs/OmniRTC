//! The parts of a video payload the forwarder needs: where keyframes start, which temporal
//! layer a packet belongs to, and the picture counters of VP8 and VP9.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoInfo {
    pub frame_start: bool,
    pub keyframe: bool,
    /// Temporal layer; 0 when the stream has none.
    pub tid: u8,
    /// This frame only references the base layer, so a receiver can step up here.
    pub layer_sync: bool,
    /// (byte position, value, is 15 bit) of the picture id.
    pub picture_id: Option<(usize, u16, bool)>,
    /// (byte position, value) of TL0PICIDX.
    pub tl0: Option<(usize, u8)>,
    /// Frames name the ones they are built on by how far back their picture ids are (VP9), so a
    /// frame left out must leave its id unused: closing the gap would break the reference.
    pub ids_keep_gaps: bool,
}

/// VP9's payload descriptor (RFC 9628).
pub fn parse_vp9(payload: &[u8]) -> Option<VideoInfo> {
    let first = *payload.first()?;
    let bit = |mask: u8| first & mask != 0;
    let (has_id, predicted, has_layers, flexible) = (bit(0x80), bit(0x40), bit(0x20), bit(0x10));
    let mut info = VideoInfo {
        frame_start: bit(0x08),
        ids_keep_gaps: true,
        ..Default::default()
    };
    let mut at = 1;
    if has_id {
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
    let mut spatial = 0;
    if has_layers {
        let layer = *payload.get(at)?;
        at += 1;
        info.tid = layer >> 5;
        info.layer_sync = layer & 0x10 != 0;
        spatial = (layer >> 1) & 0x07;
        if !flexible {
            info.tl0 = Some((at, *payload.get(at)?));
        }
    }
    // An upper spatial layer of the same picture is built on the lower one, whatever P says.
    info.keyframe = info.frame_start && !predicted && spatial == 0;
    Some(info)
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

/// Write new counters in place, keeping their width: VP8's and VP9's sit the same way.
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

    /// One L1T3 packet as browsers send it: 15-bit picture id, layers, TL0PICIDX.
    fn vp9(predicted: bool, start: bool, tid: u8, switch: bool, id: u16, tl0: u8) -> Vec<u8> {
        let flags = 0xa0 | if predicted { 0x40 } else { 0 } | if start { 0x0c } else { 0 };
        let layer = (tid << 5) | if switch { 0x10 } else { 0 };
        vec![flags, 0x80 | (id >> 8) as u8, id as u8, layer, tl0, 0xaa]
    }

    #[test]
    fn reads_and_rewrites_vp9_descriptors() {
        let mut packet = vp9(false, true, 0, false, 300, 7);
        let info = parse_vp9(&packet).unwrap();
        assert!(info.frame_start && info.keyframe && info.ids_keep_gaps);
        assert_eq!((info.tid, info.picture_id.unwrap().1, info.tl0.unwrap().1), (0, 300, 7));
        rewrite_vp8(&mut packet, &info, Some(32_767), Some(255));
        let info = parse_vp9(&packet).unwrap();
        assert_eq!((info.picture_id.unwrap().1, info.tl0.unwrap().1), (32_767, 255));
        let upper = parse_vp9(&vp9(true, true, 2, true, 1, 1)).unwrap();
        assert!(!upper.keyframe && upper.layer_sync && upper.tid == 2);
        // Not the first packet of its frame.
        assert!(!parse_vp9(&vp9(false, false, 0, false, 1, 1)).unwrap().keyframe);
        // Flexible mode has no TL0PICIDX; a 7-bit picture id; an upper spatial layer is no keyframe.
        let flexible = parse_vp9(&[0xb8, 5, 0x22, 0xaa]).unwrap();
        assert_eq!((flexible.tid, flexible.tl0, flexible.picture_id), (1, None, Some((1, 5, false))));
        assert!(!flexible.keyframe);
        // Without layer indices: one layer.
        assert!(parse_vp9(&[0x08, 0xaa]).unwrap().keyframe);
        // Cut short inside what is read.
        let whole = vp9(false, true, 0, false, 300, 7);
        for length in 0..5 {
            assert_eq!(parse_vp9(&whole[..length]), None, "{length}");
        }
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

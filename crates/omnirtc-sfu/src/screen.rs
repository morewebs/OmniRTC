//! Which codec a shared screen goes out in, said in the descriptions its publisher gets.
//!
//! AV1 sends a page of text in a fraction of VP8's bytes. The server does not transcode, so it
//! holds only while everyone in the room can play it: a publisher that offered AV1 first on its
//! screen gets it named first there, and, while someone cannot play it, not named at all. The
//! browser sends the first codec named.

use std::collections::HashSet;

use str0m::media::Mid;

/// A listener's client says in its answers that it cannot keep up with AV1 (connection/media.js).
const CANNOT: &str = "a=x-omnirtc-no-av1";

/// Whether an answer says that its sender cannot play an AV1 screen: it takes video where AV1
/// was offered and leaves it out, or says so itself. A track is offered with the codecs its
/// publisher has, so a section without AV1 in the offer says nothing.
pub(crate) fn lacks_av1(offer: &str, answer: &str) -> bool {
    if answer.lines().any(|line| line == CANNOT) {
        return true;
    }
    let has_av1 = |section: &[&str]| section.iter().any(|line| av1_pt(line).is_some());
    let offered: HashSet<&str> = sections(offer)
        .iter()
        .filter(|section| has_av1(section))
        .filter_map(|section| mid(section))
        .collect();
    sections(answer).iter().any(|section| {
        section
            .first()
            .is_some_and(|line| line.starts_with("m=video ") && !line.starts_with("m=video 0 "))
            && section.contains(&"a=recvonly")
            && !has_av1(section)
            && mid(section).is_some_and(|mid| offered.contains(mid))
    })
}

fn mid<'a>(section: &[&'a str]) -> Option<&'a str> {
    section
        .iter()
        .find_map(|line| line.strip_prefix("a=mid:"))
        .map(str::trim)
}

/// Whether the offer names AV1 before any other codec in the section of one of `mids`.
pub(crate) fn offers_av1_first(sdp: &str, mids: &HashSet<Mid>) -> bool {
    sections(sdp)
        .iter()
        .filter(|s| named(s, mids))
        .any(|section| {
            let first = section
                .first()
                .and_then(|line| line.split(' ').nth(3))
                .unwrap_or_default();
            section.iter().any(|line| av1_pt(line) == Some(first))
        })
}

/// The sections the offer sends video in with AV1 named before any other codec: a camera's as
/// well as a screen's.
pub(crate) fn sent_in_av1(sdp: &str) -> HashSet<Mid> {
    sections(sdp)
        .iter()
        .filter(|s| s.contains(&"a=sendonly") || s.contains(&"a=sendrecv"))
        .filter_map(|section| {
            let mid = Mid::from(section.iter().find_map(|l| l.strip_prefix("a=mid:"))?.trim());
            offers_av1_first(sdp, &HashSet::from([mid])).then_some(mid)
        })
        .collect()
}

/// The description with AV1 named first in the sections of `mids`, or not at all there.
pub(crate) fn choose(sdp: &str, mids: &HashSet<Mid>, av1: bool) -> String {
    let mut out = String::new();
    for section in sections(sdp) {
        let mut chosen: Vec<&str> = Vec::new();
        if named(&section, mids) {
            chosen.extend(section.iter().filter_map(|line| av1_pt(line)));
            let resends: Vec<&str> = section
                .iter()
                .filter_map(|line| line.strip_prefix("a=fmtp:")?.split_once(" apt="))
                .filter(|(_, of)| chosen.contains(&of.trim()))
                .map(|(pt, _)| pt)
                .collect();
            chosen.extend(resends);
        }
        for line in section {
            let about = ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"]
                .iter()
                .find_map(|key| line.strip_prefix(key))
                .and_then(|rest| rest.split(' ').next());
            if !av1 && about.is_some_and(|pt| chosen.contains(&pt)) {
                continue;
            }
            if line.starts_with("m=") && !chosen.is_empty() {
                let fields: Vec<&str> = line.split(' ').collect();
                let (head, pts) = fields.split_at(fields.len().min(3));
                let mut kept: Vec<&str> = head.to_vec();
                if av1 {
                    kept.extend(pts.iter().filter(|pt| chosen.contains(pt)));
                }
                kept.extend(pts.iter().filter(|pt| !chosen.contains(pt)));
                out.push_str(&kept.join(" "));
            } else {
                out.push_str(line);
            }
            out.push_str("\r\n");
        }
    }
    out
}

/// The session's lines and then each media section's.
fn sections(sdp: &str) -> Vec<Vec<&str>> {
    let mut sections: Vec<Vec<&str>> = vec![Vec::new()];
    for line in sdp.lines() {
        if line.starts_with("m=") {
            sections.push(Vec::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push(line);
        }
    }
    sections
}

fn named(section: &[&str], mids: &HashSet<Mid>) -> bool {
    section
        .iter()
        .filter_map(|line| line.strip_prefix("a=mid:"))
        .any(|mid| mids.contains(&Mid::from(mid.trim())))
}

/// The payload type an `a=rtpmap` line gives to AV1.
fn av1_pt(line: &str) -> Option<&str> {
    let (pt, codec) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
    codec.to_ascii_uppercase().starts_with("AV1/").then_some(pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(mid: &str, direction: &str, pts: &str) -> String {
        format!(
            "m=video 9 X {pts}\r\na=mid:{mid}\r\na={direction}\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:45 AV1/90000\r\na=rtcp-fb:45 nack\r\na=fmtp:45 profile=0\r\na=rtpmap:46 rtx/90000\r\na=fmtp:46 apt=45\r\n"
        )
    }

    #[test]
    fn av1_is_named_first_or_not_at_all_in_the_named_section_only() {
        let sdp = format!(
            "v=0\r\n{}{}",
            video("a", "recvonly", "96 45 46"),
            video("s", "recvonly", "96 45 46")
        );
        let mids = HashSet::from([Mid::from("s")]);
        assert!(!offers_av1_first(&sdp, &mids));
        let first = choose(&sdp, &mids, true);
        assert_eq!(
            first,
            format!(
                "v=0\r\n{}{}",
                video("a", "recvonly", "96 45 46"),
                video("s", "recvonly", "45 46 96")
            )
        );
        assert!(offers_av1_first(&first, &mids));
        let without = choose(&first, &mids, false);
        let plain = "m=video 9 X 96\r\na=mid:s\r\na=recvonly\r\na=rtpmap:96 VP8/90000\r\n";
        assert_eq!(
            without,
            format!("v=0\r\n{}{plain}", video("a", "recvonly", "96 45 46"))
        );
        // The listener that was offered both and answers without AV1.
        assert!(lacks_av1(&first, &without));
        assert!(!lacks_av1(&first, &first));
    }

    #[test]
    fn a_camera_offered_in_av1_first_is_chosen_for_too_and_what_is_received_is_not() {
        let sdp = format!(
            "v=0\r\n{}{}{}",
            video("c", "sendonly", "45 46 96"),
            video("o", "sendonly", "96 45 46"),
            video("r", "recvonly", "45 46 96")
        );
        assert_eq!(sent_in_av1(&sdp), HashSet::from([Mid::from("c")]));
    }

    #[test]
    fn only_what_is_taken_and_was_offered_counts_as_lacking() {
        let section = |port: u16, direction: &str, codec: &str| {
            format!(
                "v=0\r\nm=video {port} X 96\r\na=mid:v\r\na={direction}\r\na=rtpmap:96 {codec}/90000\r\n"
            )
        };
        let offer = section(9, "sendonly", "AV1");
        assert!(lacks_av1(&offer, &section(9, "recvonly", "VP8")));
        assert!(!lacks_av1(&offer, &section(0, "recvonly", "VP8")));
        assert!(!lacks_av1(&offer, &section(9, "sendonly", "VP8")));
        // A camera sent in VP8 is offered without AV1, and says nothing about who plays it.
        assert!(!lacks_av1(
            &section(9, "sendonly", "VP8"),
            &section(9, "recvonly", "VP8")
        ));
        assert!(lacks_av1("", "v=0\r\na=x-omnirtc-no-av1\r\n"));
        // Nonsense changes nothing and breaks nothing.
        for junk in ["", "m=", "m=video", "a=mid:", "a=rtpmap:", "a=fmtp: apt="] {
            choose(junk, &HashSet::from([Mid::from("s")]), false);
            lacks_av1(junk, junk);
        }
    }
}

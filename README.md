# OmniRTC

Real-time voice and video for bad networks.

OmniRTC is a media server and browser client built around one rule: if a connection carries anything at all, people can still hear each other. It targets slow, lossy and unstable links, such as crowded mobile data.

**Status: early development.** The API will change, and it is not ready for production. Performance numbers will appear here once they can be reproduced with the tools in this repository.

## Goals

- Voice first, then the shared screen, then cameras, when there is not room for everything. A screen's keyframe does not hold the cameras up: those shown keep their rate while it is sent.
- On a link too narrow for every voice as sent, open microphones nobody speaks into are left out, frames share packets, and only then are speakers limited to the loudest. This is for ordinary WebRTC audio; the browser client's voice channel is not rationed yet (see Repair).
- Random packet loss is repaired, not mistaken for a full link.
- Sound returns in under a second after switching networks, without a tap.
- Every decision can be tested on a simulated network, without a browser.

## Layout

| Path | Contents |
|---|---|
| `crates/omnirtc-core` | Bandwidth control, priorities, pacing, repair and path changes. No I/O |
| `crates/omnirtc-voice` | Voice packet format, error correction and jitter buffer. No I/O |
| `crates/omnirtc-sim` | Deterministic network simulator |
| `crates/omnirtc-sfu` | Media server |
| `packages/client` | Browser client |

ICE, DTLS, SRTP and SDP on the server come from [str0m](https://github.com/algesten/str0m). OmniRTC does not implement its own cryptography.

## A bad upload

What a publisher loses on the way up, everyone misses, and its voice shares the link with its video. The server asks for lost video again only once a gap is older than the link's reordering, once a round trip, while it can still be played, only for layers somebody takes, and, on a link that keeps losing, within 40% of what is received (50% for keyframes); what a single short cut took is asked for in full. While more than about 15% is lost it forwards only the smallest camera layer, whose frames come through whole far more often. The browser client stops its camera, then its screen share, when the browser estimates the uplink too narrow for them and voice, and tries them again later.

On links losing about 30%, turn on emergency repair, which allows 150%:

```rust
server.set_emergency_repair(true);              // every room
server.set_room_emergency_repair("room", true)?; // one room
```

Video has no redundancy on the way up, so a picture still stops at heavy loss. Voice is covered by the redundant copies the browser sends, and better by the client's `redundancy` option.

## Build

```sh
cargo test --workspace
cd packages/client && npm test
```

The server contains a panic of the WebRTC stack to the datagram that caused it, which needs unwinding: an application built with `panic = "abort"` loses that.

## Repair

Resends and redundant voice copies to a listener draw on one budget, voice first. By default voice repair stays within 4.5 times the voice and video resends within 40% of the video; a video resend also has to keep all resends and copies within half of the media, which only a resent keyframe may use in full (all over two seconds, plus 64 kbit/s so that low bitrates can still be repaired). Video parity, where on, has its own allowance of 80% of the video on top of that. Media and repair stay inside the bandwidth estimate, except that a link filled by media may still carry a fifth of it in repair; video resends leave room there for voice copies. A packet is not resent if it has arrived, was sent less than a round trip ago or can no longer be played.

The default spends little. Where links lose a quarter of everything or more, turn on emergency repair, at any time and without reconnecting anyone. It acts for a listener whose downlink loses more than 15% (not counting a single gap), until it has lost less than 8% for a few seconds; everyone else is served as usual. For those listeners it spends on getting through instead of on sharpness: the small pictures, parity sent with them (more of it above 35% loss) so that most lost packets are rebuilt at once, more voice copies, and a repair allowance not held down to the bandwidth estimate. A link estimated under 1.2 Mbit/s gets no parity, only resends. It costs several times the bytes of the pictures shown. It works on what the server sends; for lossy uploads turn on the client's `redundancy` option (which cannot be combined with the voice channel).

```rust
server.set_emergency_repair(true);              // every room
server.set_room_emergency_repair("room", true)?; // one room
```

The browser client's voice channel carries its repairs inside its own packets, so the server adds no copies to them, in an emergency either: the speaker decides how much to send from what listeners report. Those packets cannot share a packet, and the server forwards all of them however narrow the link, because a client takes a voice that is held back for a broken media path and would fetch it again over the relay.

An application that pings its signalling can pass `signalHeardAt` to `MediaConnection`, so that a connection is kept through an outage instead of replaced while signalling is silent too.

`PeerMetrics` counts resent, parity and copied bytes, and the bytes of repair refused (`capped_bytes`).

Off unless turned on: emergency repair, video parity, and the client's uplink `redundancy`.

## Measuring

These scorecards run the real decision code over the simulator's named network profiles on a virtual clock, and print CSV lines for comparing before and after.

```sh
# The media server between WebRTC stacks: voice, camera, screen share, estimate, repair overhead.
cargo test --release -p omnirtc-sfu scorecard -- --ignored --nocapture
# Crowded calls on narrow links: several talkers and open microphones.
cargo test --release -p omnirtc-sfu voices -- --ignored --nocapture
# The same server with a speaker publishing voice, camera and screen over a bad uplink.
cargo test --release -p omnirtc-sfu upload_scorecard -- --ignored --nocapture
# Slow and lossy together: 80, 300 and 1000 kbit/s, random and bursty loss, one and two talking.
cargo test --release -p omnirtc-sfu narrowloss -- --ignored --nocapture
# The browser's own voice channel (error correction, jitter buffer, protection level).
node packages/client/scorecard/voice.js
# The `redundancy` option on lossy and narrow uplinks, against what a browser sends alone.
node packages/client/scorecard/uplink.js
# Voice over two paths (media and relay) when the media path dies.
node packages/client/scorecard/failover.js
```

`SCORE=loss10,mobile` and `SEEDS=3` narrow the first; all take `SEEDS`, and `voice.js` the profiles as an argument. What the first models of a browser, and leaves out, is described in [its module](crates/omnirtc-sfu/src/proving/mod.rs).

The scripts run by Node repeat exactly. The two run by Cargo do not quite: str0m draws random stream ids, which changes the order of packets sent in the same millisecond. Over its 10 seeds, voice heard repeats within a point; frozen video can move by about 10 points and resent bytes by 8 on the worst profiles. A frame that is not repaired can stand the picture for the 3 s the model waits before asking for a keyframe, so compare frozen shares over many seeds.

## Video parity

`Server::set_video_parity(true)` sends parity (ULPFEC, RFC 5109, inside RFC 2198) with VP8 video to a listener that is losing packets and whose answer takes it, so that most lost packets are rebuilt at once instead of asked for again. It is **off by default**. The table below is from the simulator, with its model of a receiver; what real browsers did is under [Real browsers](#real-browsers). Emergency repair sends it too, so every offer now names the two payload types, whether or not anything is ever sent under them.

- Only the base temporal layer and keyframes are covered. Each parity packet reaches back one frame, in overlapping groups.
- Above 2% loss there is one parity packet per two covered packets, above 10% one per packet; none on a healthy or full link.
- **Only where there is room.** Parity starts when every source at its best, with the parity on it, fits what the link carries with 15% to spare, and stops when that no longer holds. It takes nothing from the video budget: on a link too small for that, lost packets are asked for again, which costs only what was lost.
- A covered packet is never resent the usual way: a request for it is answered with parity over it alone. Packets as sent carry padding that a browser drops from a resent one, which would spoil any later rebuilding. By its source, libwebrtc keeps only the newest 48 packets it took this way, so a request for an older one goes unmet (at 1 Mbit/s of covered video that is under half a second).

Scorecard over 40 seeds, camera frozen share, parity off and on. Figures move by several points between runs.

| Downlink | Frozen, off | Frozen, on | Frozen, off, nothing resent | Frozen, on, nothing resent |
|---|---|---|---|---|
| 5% loss | 0% | 0% | 89% | 1% |
| 10% loss | 1% | 0% | 96% | 9% |
| 20% loss | 9% | 1% | 92% | 22% |
| 30% loss | 39% | 11% | 96% | 63% |

What it costs and where it does not help:

- Parity of about half the media at 20% loss.
- **On a link of about 2 Mbit/s with 20% loss it makes things worse**: camera frozen about 50% of the time against 20%, and a little less voice heard; at 10% loss it is frozen somewhat more too (about 5% against 1%). Do not turn it on for such links.
- On a 1 Mbit/s or 600 kbit/s link with loss it stays almost entirely off.
- Short bursts of total loss take the parity along with the frame.
- The model receiver skips a late frame once a newer one is shown. Parity shows base frames sooner, so resent upper-layer frames are skipped more often and screen frame rate reads lower. A jitter buffer should win that back; it was not tried.

`PARITY=on` turns it on in the scorecard, `RESENDS=off` stops all resending of video, `DELAY_MS=100` lengthens the round trip and `RATE_KBPS=1000` narrows the link of any profile.

## Real browsers

`crates/omnirtc-sfu/examples/lab` is the server with a relay that loses, delays and throttles packets, and scripts that drive headless, muted browsers against it (`run.mjs` says how to set them up). The figures below are from Chrome 159 on Linux, 20 s a run. They vary from run to run. The server's monotonic clock must run true: with one 3.7% fast, Chrome took it for a growing queue and sent about 100 kbit/s on a free link.

Video parity, one camera of 24 frames a second (some 420 frames a run), `fec.mjs`:

- With nothing resent, 5% loss showed 26 to 64 frames without parity and 230 to 351 with it; 10% loss 2 to 27 and 265 to 325. No picture arrived corrupted, in these runs or any other.
- **With resends on it buys little.** On a short path neither side froze to speak of at 5 or 10% loss, and parity added 30 to 55% to the bytes. With 100 ms of round trip at 5% loss, 10 runs of each, the picture froze 19 times without it and 3 times with it.
- At 10% loss and more on that 100 ms path the server sent little either way, often only the small picture, so parity could not be judged there.
- Firefox takes it too. Chrome counts no parity packets in its video statistics, so decoded frames are the evidence.

Shared screen, two qualities of 1280x720, `share.mjs`:

- Chrome sends the sharp one (15 frames a second) beside the light one (3) from about 1.2 Mbit/s of uplink, reliably from 1.5, and with a camera on at 2.5 but not at 1.5. At 1 Mbit/s and below it sends the light one only, so the client switches that one off. Viewers' frames a second on a slide, without and with the switch: 1 Mbit/s 2.5 and 8 to 13, 600 kbit/s 2.5 and 12 to 15, 250 kbit/s 1.8 and 2 to 10. In 3 of some 40 limited runs the switch did not happen, for a reason not found.
- Firefox gives no uplink estimate. The same switch works there (2 frames a second without and 9 with, at 600 kbit/s and at 1 Mbit/s), and the light quality then stays off.
- Screen keyframes were 12 to 25 kB for a slide, 16 to 45 kB for code and 48 to 88 kB for a page of small text. Such a page, unchanged, did not reach a viewer on a 200 kbit/s downlink within a minute.

WebKit, as built for Playwright on Linux (not Safari), refuses scalability modes; the client then goes without them. It sends one full-size camera encoding whatever the caps say, and Chrome showed it in one run and hardly at all in another.

## License

[Apache License 2.0](LICENSE)

# OmniRTC

Real-time voice and video for bad networks.

OmniRTC is a media server and browser client built around one rule: if a connection carries anything at all, people can still hear each other. It targets slow, lossy and unstable links, such as crowded mobile data.

**Status: early development.** The API will change, and it is not ready for production. Performance numbers will appear here once they can be reproduced with the tools in this repository.

## Goals

- Voice first, then the shared screen, then cameras, when there is not room for everything.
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

## Measuring

Two scorecards run the real decision code over the simulator's named network profiles on a virtual clock, and print CSV lines for comparing before and after.

```sh
# The media server between WebRTC stacks: voice, camera, screen share, estimate, repair overhead.
cargo test --release -p omnirtc-sfu scorecard -- --ignored --nocapture
# The same server with a speaker publishing voice, camera and screen over a bad uplink.
cargo test --release -p omnirtc-sfu upload_scorecard -- --ignored --nocapture
# The browser's own voice channel (error correction, jitter buffer, protection level).
node packages/client/scorecard/voice.js
# The `redundancy` option on lossy and narrow uplinks, against what a browser sends alone.
node packages/client/scorecard/uplink.js
```

`SCORE=loss10,mobile` and `SEEDS=3` narrow the first; the second takes the profiles as an argument and `SEEDS` too, and the third `SEEDS`. What the first models of a browser, and leaves out, is described in [its module](crates/omnirtc-sfu/src/proving/mod.rs).

The second repeats exactly. The first does not quite: str0m draws random stream ids, which changes the order of packets sent in the same millisecond. Over its 10 seeds, voice heard repeats within a point; frozen video can move by about 10 points and resent bytes by 8 on the worst profiles.

## License

[Apache License 2.0](LICENSE)

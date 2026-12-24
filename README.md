# OmniRTC

Real-time voice and video for bad networks.

OmniRTC is a media server and browser client built around one rule: if a connection carries anything at all, people can still hear each other. It targets slow, lossy and unstable links, such as crowded mobile data.

**Status: early development.** The API will change, and it is not ready for production. Performance numbers will appear here once they can be reproduced with the tools in this repository.

## Goals

- Voice first, then the shared screen, then cameras, when there is not room for everything.
- On a link too narrow for every voice as sent, open microphones nobody speaks into are left out, frames share packets, and only then are speakers limited to the loudest.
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
# Crowded calls on narrow links: several talkers and open microphones.
cargo test --release -p omnirtc-sfu voices -- --ignored --nocapture
# Slow and lossy together: 80, 300 and 1000 kbit/s, random and bursty loss, one and two talking.
cargo test --release -p omnirtc-sfu narrowloss -- --ignored --nocapture
# The browser's own voice channel (error correction, jitter buffer, protection level).
node packages/client/scorecard/voice.js
```

`SCORE=loss10,mobile` and `SEEDS=3` narrow the first; the second takes the profiles as an argument and `SEEDS` too. What the first models of a browser, and leaves out, is described in [its module](crates/omnirtc-sfu/src/proving/mod.rs).

The second repeats exactly. The first does not quite: str0m draws random stream ids, which changes the order of packets sent in the same millisecond. Over its 10 seeds, voice heard repeats within a point; frozen video can move by about 10 points and resent bytes by 8 on the worst profiles.

## License

[Apache License 2.0](LICENSE)

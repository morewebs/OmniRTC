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

## Build

```sh
cargo test --workspace
cd packages/client && npm test
```

## License

[Apache License 2.0](LICENSE)

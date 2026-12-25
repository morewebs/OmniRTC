# Arena

The same call on the same bad network, through OmniRTC and through other open-source media
servers, each with its own client, in real headless Chrome. What the listener decodes is
measured; no engine is asked how it did.

## Run

One round, on a throwaway Linux CI machine (it needs sudo, Chrome, `tc`, Node and Rust, and it
creates network namespaces). From the repository root:

```sh
bash bench/arena/run.sh <round>                      # all conditions on one machine, about 100 min
SHARD=3 SHARDS=8 bash bench/arena/run.sh <round>     # machine 3 of 8, about 13 min
```

Narrow it with `--conditions loss10,outage5`, `--directions down`, `--contestants omnirtc,livekit`.
Every machine writes `out/results-r<round>-s<shard>.jsonl`. Put the rounds together with:

```sh
node bench/arena/report.mjs bench/arena/results <directory of downloaded outputs>...
```

which writes `results.json` (every call, every measure) and `table.md` (median and range).

**Testing another engine** (same server API and client API) is one step, then run as above:

```sh
bash bench/arena/swap-engine.sh <path to the other copy>
```

Each result carries `engine`, a hash of `crates/` and `packages/client/src`.

`results/` holds three rounds of engine `1485a46b48f7` (`table.md`, and `results.json` with every
call).

## The call

- One speaker sends synthetic sound, a 640x360 moving picture at 30 fps and a 1280x720 screen of
  scrolling text at 5 fps. One listener receives all three.
- The server runs outside the clients' network namespaces. Each client is behind its own router
  namespace, so all media crosses two veth pairs. Segmentation offload is off, so netem loses
  single packets.
- Every link has 40 ms round trip. A condition changes one direction of one client: the listener's
  downlink or the speaker's uplink (`lib/conditions.mjs`). Outage, long round trip and address
  change also touch the other direction.
- The rate limit is htb with a 300 ms tail-drop queue, one hop after netem's delay and loss.
- The unimpaired client joins first; 4 s later the other joins on the already bad network.
  Measuring starts 12 s after that and lasts 30 s (40 s for the outage).
- Contestants run one after another on the same machine, in an order shuffled per round and cell.

## The measures

| Name | Meaning |
|---|---|
| audio heard % | The sound is a tone that changes every 40 ms in a known pseudo-random order. Share of the sent time that came out of the listener's decoder, in order. Concealment counts only where it happens to sound right |
| longest gap s | Longest run of sent slots that never came out |
| audio / video delay ms | Median from being generated to being decoded |
| video frozen % | Share of the window in which the newest camera frame was over 500 ms old (screen: 1000 ms). Frames are identified by a counter drawn in the picture |
| video fps, size | New camera frames per second; the commonest decoded size |
| join s | From the impaired client's join call to the first sound, or picture, sent after it. `never` if none by the end |
| back s | From the link returning (outage) or the address changing, to the first sound or picture sent after it |
| wire kbit/s | IP bytes received over the tested link, everything included |
| overhead % | Downlink only. Wire bytes over the RTP payload bytes the browser counted, less retransmissions and FEC. Redundancy inside the payload (audio RED, OmniRTC's voice padding) counts as media |

`results.json` also has the measured link loss, queue drops, mean packet size, the selected
candidate pair, codecs, and Chrome's own concealment share.

The measuring is checked on known input by `lib/analyze.test.js`, and on a real call by the
`cut` condition (`--conditions clean,cut`): clean must read about 100% heard and cut 0%.

## Contestants and settings

Versions are pinned in `run.sh` and `package.json` and printed to `out/versions.txt`. Nothing
third-party is kept in the repository.

| Name | Server | Client | Settings |
|---|---|---|---|
| `omnirtc` | `servers/omnirtc` on `omnirtc-sfu`: UDP and ICE-TCP, camera pausing on | `packages/client` `MediaConnection` and `SignalSocket` | Library defaults: RED + Opus, VP8 simulcast 120 and 600 kbit/s, screen 1.2 Mbit/s. `moved()` on the browser's network events |
| `omnirtc-voice` | the same, plus the voice relay | the same, plus `createVoice` | Where the client has no `voice/red.js` (the channel then protects nothing inside RED), RED is taken out of both descriptions, leaving plain Opus. Otherwise wired as it comes |
| `livekit` | LiveKit server 1.14.1 (Apache-2.0), UDP mux and TCP, default congestion control | livekit-client 2.26.3 (Apache-2.0) | `adaptiveStream` (camera shown at 640x360, screen at 1280x720), `dynacast`; all else default (audio RED and DTX, VP8 simulcast) |
| `mediasoup` | mediasoup 3.40.0 (ISC), `servers/mediasoup.mjs` | mediasoup-client 3.29.0 (ISC) | From mediasoup-demo: Opus stereo/DTX/FEC/NACK, VP8 L1T3 at /4 500 kbit/s and full 5 Mbit/s, start bitrate 1000, initial outgoing 1 Mbit/s, UDP and TCP; screen one L1T3 layer. ICE restart on `disconnected`/`failed`, signalling that reconnects |

Janus and Jitsi Videobridge are not included.

## Limits

- One room, one speaker, one listener. Nothing about scale, several speakers or CPU cost.
- A tone is not speech: codecs, DTX and concealment treat speech differently. No quality score
  (POLQA, ViSQOL) is computed, and no picture quality beyond size and frame rate.
- netem and htb are a model, not a mobile network: no radio scheduling, no reordering or jitter
  beyond queueing, no blocking of UDP, no carrier NAT.
- Chrome on Linux only; no phones.
- Bitrate caps differ by library (see above), so on clean links the wire rates are not comparable.
- mediasoup is a library: its signalling and reconnect logic here are the arena's, not the
  project's.
- Each call shares a 4-core machine with its server and both browsers.
- Three rounds are few. Where a range is wide, the median says little: read the range.
- `audio delay ms` is what each client chose to buffer. More delay buys more sound heard, so read
  the two together.
- The screen's code is read from its top strip. A screen counted as frozen may be a layer that
  was never sent or never completed; the table does not say which.

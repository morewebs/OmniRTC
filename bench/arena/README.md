# Arena

The same call on the same bad network, through OmniRTC and through other open-source media
servers, each with its own client, in real headless Chrome. What the listener decodes is
measured; no engine is asked how it did.

## Run

One round, on a throwaway Linux CI machine (it needs sudo, Chrome, `tc`, Node, Rust and Python 3,
and it creates network namespaces). From the repository root:

```sh
SHARD=3 SHARDS=12 bash bench/arena/run.sh <round>    # machine 3 of 12
```

A full round is 45 cells times 6 contestants, about 270 calls of about 65 s each: close to 5
machine-hours. On 10 machines: 4 to 6 minutes to fetch and build, then 7 to 16 of calls (two-party
calls three at a time on each machine, `LANES`; rooms one at a time): **11 to 21 minutes a machine**,
a little over the 15 aimed at, plus however long the runners take to be free.
Narrow it with `--conditions loss10,outage5`, `--directions down`, `--contestants omnirtc,livekit`
(Jitsi and Janus are installed only when a named contestant needs them). Every machine writes
`out/results-r<round>-s<shard>.jsonl`. Put the rounds together with:

```sh
node bench/arena/report.mjs bench/arena/results <directory of downloaded outputs>...
node bench/arena/gaps.mjs bench/arena/results/results.json omnirtc          # or omnirtc-voice
node bench/arena/gaps.mjs bench/arena/results/results.json --spread
```

`results/` holds the last three rounds: `results.json`, `table.md` and `gaps.txt` (the gap list).

`report.mjs` writes `results.json` (every call, every measure) and `table.md` (median and range).
`gaps.mjs` lists every measure where the best rival is ahead by more than the margin, and counts
the old contest's measures and conditions apart from what was added since.

**Testing another engine** (same server API and client API) is one step, then run as above:

```sh
bash bench/arena/swap-engine.sh <path to the other copy>
```

Each result carries `engine`, a hash of `crates/` and `packages/client/src`.

## The call

- One speaker sends synthetic sound (or recorded speech, in the `speech-*` conditions), a 640x360
  moving picture at 30 fps and a 1280x720 screen of scrolling text at 5 fps. One listener
  receives all three.
- The server runs outside the clients' network namespaces. Each client is behind its own router
  namespace, so all media crosses two veth pairs. Segmentation offload is off, so netem loses
  single packets.
- Every link has 40 ms round trip. A condition changes one direction of one client: the listener's
  downlink or the speaker's uplink (`lib/conditions.mjs`). Outage, long round trip, address change
  and `duplex-*` also touch the other direction; `noudp` drops all UDP at that client's router.
- The rate limit is htb with a 300 ms tail-drop queue, one hop after netem's delay and loss.
- The unimpaired client joins first; 4 s later the other joins on the already bad network.
  Measuring starts 12 s after that and lasts 30 s (40 s for the outage, 45 s for `step`).
- Contestants run one after another on the same machine, in an order shuffled per round and cell.
- Added conditions: `jitter` (20 to 80 ms one way, packets overtake each other), `noudp`, `step`
  (2 Mbit/s, 300 kbit/s for 15 s, 2 Mbit/s again), `duplex-loss10-1mbit`, four with speech, and
  three rooms: three talkers at once, the same with 10% loss, and one speaker with six listeners.

## The measures

| Name | Meaning |
|---|---|
| audio heard % | The sound is a tone that changes every 40 ms in a known pseudo-random order. Share of the sent time that came out of the listener's decoder, in order. Concealment counts only where it happens to sound right |
| longest gap s | Longest run of sent slots that never came out |
| audio / video delay ms | Median from being generated to being decoded |
| video frozen % | Share of the window in which the newest camera frame was over 500 ms old (screen: 1000 ms). Frames are identified by a counter drawn in the picture |
| video fps, size | New camera frames per second; the commonest decoded size |
| speech MOS | ViSQOL 3 in speech mode (Google, Apache-2.0), through `visqol-python` 3.8.0 (Apache-2.0) with its lattice mapping: the decoded sound against the speech sent, in 10 s pieces, 1 to about 4.5. Silence scores 1. The speech is 24 sentences of CMU ARCTIC (two American voices, free for any use), fetched at run time and pinned by hash |
| speech delay ms | The shift at which what was heard lines up with what was sent |
| video SSIM, PSNR | Once a second, the frame on the display, stretched to display size (camera 640x360, screen 1280x720), against the same frame of the source, without the code strip; median. A picture that never showed is 0. **A frozen picture is compared with its own source frame: read this with `video frozen %`** |
| screen SSIM, text read % | The same for the screen; and about six of those screens go to Tesseract: share of the sent characters read back, in order |
| server CPU %, per listener | Processor time of the server's processes (with their children) over the window; in a room, divided by the listeners. No per-listener figure if any of them received nothing. Jitsi: the bridge only |
| join s | From the impaired client's join call to the first sound, or picture, sent after it. `never` if none by the end |
| back s | From the link returning (outage) or the address changing, to the first sound or picture sent after it |
| wire kbit/s | IP bytes received over the tested link, everything included |
| overhead % | Downlink only. Wire bytes over the RTP payload bytes the browser counted, less retransmissions and FEC. Redundancy inside the payload (audio RED, OmniRTC's voice padding) counts as media |

`results.json` also has the measured link loss, queue drops, mean packet size, the selected
candidate pair, codecs, and Chrome's own concealment share.

The measuring is checked on known input. `lib/analyze.test.js`: the tone, the picture code, three
talkers mixed into one stream, SSIM and PSNR, the text score, the gap list. On every runner before
a round (`run.mjs --selfcheck`): ViSQOL on delayed, holed, silent and wrong speech; SSIM and OCR on
the source shrunk to half, quarter and sixth size; the CPU meter on a busy loop; and packets sent
through `clean`, `jitter`, `noudp`, `step` and `duplex-*` in both directions (`lib/netcheck.mjs`).
The `cut` condition checks a real call: clean reads about 100% heard, cut 0%.

## Margins

`gaps.mjs` calls a rival ahead only beyond these; the first ten are the old contest's, unchanged.
To justify them, the same engine and harness ran two full rounds (540 calls; `gaps.mjs
--spread` on any results prints this). For each measure and each cell and contestant, the spread is
how far the two identical runs landed from each other:

| measure | margin | median spread | 3 in 4 within | 9 in 10 within |
|---|---|---|---|---|
| audio heard % | 1 | 0.13 | 0.54 | 1.5 |
| longest gap s | 0.1 | 0 | 0.04 | 0.08 |
| audio delay ms | 20 | 9 | 26 | 137 |
| video frozen % | 3 | 0.07 | 4.6 | 18 |
| video delay ms | 30 | 9 | 44 | 300 |
| screen frozen % | 3 | 0 | 4.1 | 14 |
| join sound s | 0.2 | 0.08 | 0.39 | 1.1 |
| join picture s | 0.2 | 0.15 | 0.73 | 1.5 |
| sound back s | 0.2 | 0.01 | 0.03 | 0.06 |
| picture back s | 0.2 | 0.05 | 0.07 | 0.08 |
| speech MOS | 0.2 | 0.07 | 0.19 | 0.38 |
| speech delay ms | 40 | 7 | 25 | 40 |
| video SSIM | 0.02 | 0.006 | 0.018 | 0.064 |
| screen SSIM | 0.02 | 0 | 0 | 0.002 |
| screen text read % | 5 | 0 | 0 | 0.03 |
| server CPU % per listener | 0.5 | 0.27 | 0.57 | 1.5 |

So a margin covers the usual difference between identical runs, and for delays, freezing, joining
and server CPU it does not cover the worst quarter or so: **one cell beyond the margin is not proof**.
The gap list therefore marks with `*` the cells where every one of our rounds is worse than every
one of the rival's. Read the marked ones first. The margins for frame rate (2 camera, 0.5 screen
frames a second), PSNR (1 dB) and overhead (5 points) are choices: small enough to matter, checked
against the spread in the same way.

The three rounds in `results/` spread wider than that table (a range over three is larger than over
two): median spread of audio delay 17 ms, join sound 0.22 s, **join picture 0.37 s, above its 0.2 s
margin**, speech MOS 0.17, server CPU per listener 0.49. Trust unmarked cells in those little. A `*`
is not certainty either: with three rounds each, two identical engines would separate fully in one
direction about 1 time in 20, and there are some 700 comparisons.

### Calls side by side

Three calls at once was checked before it was used: a full round of the same engine against the two
one-call-at-a-time rounds above. On nearly every measure it landed as far from them as they landed
from each other (median difference: heard 0.11 against 0.13 points, audio delay 9.5 against 9.3 ms,
video SSIM 0.007 against 0.006, speech MOS 0.10 against 0.07). Two things moved: **Jitsi joined
0.8 s (sound) and 1.3 s (picture) later and used 3 points more server CPU**; the others moved by under
0.1 s and 0.5 points. Jitsi's join and CPU figures are therefore pessimistic. It leads on neither.
That round ran rooms one at a time too: at three at once they filled the processor (92 to 98%) and
lost frames.

## Contestants and settings

Versions are pinned in `run.sh` and `package.json` and printed to `out/versions.txt`. Nothing
third-party is kept in the repository.

| Name | Server | Client | Settings |
|---|---|---|---|
| `omnirtc` | `servers/omnirtc` on `omnirtc-sfu`: UDP and ICE-TCP, camera pausing on | `packages/client` `MediaConnection` and `SignalSocket` | Library defaults: RED + Opus, VP8 simulcast 120 and 600 kbit/s, screen 1.2 Mbit/s. `moved()` on the browser's network events |
| `omnirtc-voice` | the same, plus the voice relay | the same, plus `createVoice` | Where the client has no `voice/red.js` (the channel then protects nothing inside RED), RED is taken out of both descriptions, leaving plain Opus. Otherwise wired as it comes |
| `livekit` | LiveKit server 1.14.1 (Apache-2.0), UDP mux and TCP, default congestion control | livekit-client 2.26.3 (Apache-2.0) | `adaptiveStream` (camera shown at 640x360, screen at 1280x720), `dynacast`; all else default (audio RED and DTX, VP8 simulcast) |
| `mediasoup` | mediasoup 3.40.0 (ISC), `servers/mediasoup.mjs` | mediasoup-client 3.29.0 (ISC) | From mediasoup-demo: Opus stereo/DTX/FEC/NACK, VP8 L1T3 at /4 500 kbit/s and full 5 Mbit/s, start bitrate 1000, initial outgoing 1 Mbit/s, UDP and TCP; screen one L1T3 layer. ICE restart on `disconnected`/`failed`, signalling that reconnects |

| `janus` | Janus 1.4.7 (GPL-3.0), built from its release tag, videoroom plugin | its `janus.js` 1.4.7 as the videoroom demo uses it, simulcast on | The sample configuration, with no REMB cap. ICE-TCP (with ICE Lite) only under `noudp`: with it on, the browser ran whole calls over TCP with UDP open. ICE restart added as for mediasoup |
| `jitsi` | Jitsi Videobridge 2.3-388, Jicofo 1.0-1251, Prosody, nginx, coturn: the quick-install packages of jitsi-meet 2.0.11653 (Apache-2.0) | `lib-jitsi-meet` with the installed web configuration; peer to peer off; told of the browser's online and offline events, as the web application does | As installed, with the receiver and sender constraints the web app sets |

What the arena does so that the two newcomers work at all, each as a real deployment would have it:

- **Janus** runs in its own network namespace with a routed link. libnice sends on the interface
  that holds the server's address; on the arena's dummy interface every UDP packet was lost.
- **Jitsi** gets a certificate the browser trusts and coturn can read (TURN over TLS refuses a
  self-signed one), and coturn may relay to the bridge's address, which is private only because
  this is a test network. Its web server listens on the arena's address only.

## Limits and fairness

- Rooms are small: three talkers or six listeners, downlink only. Server CPU for so few is a few
  percent of one core; it says nothing about hundreds. In `room-6listeners` seven browsers share
  the machine.
- Each machine runs three two-party calls at once (`LANES`), each in its own network and mount
  namespaces with its own links; Jitsi's always in the first, the machine's own. Rooms run alone:
  at three at once they filled the processor and lost frames. A 4-core machine is 2 physical
  cores, so calls can slow each other. The order is shuffled per round, so no contestant is singled
  out, but `machine CPU %` includes the neighbours and server CPU time is a little inflated.
- The CPU window starts 12 s after joining and every server is freshly started. A JVM (Jitsi) is
  still warming up then: its CPU figure is pessimistic.
- After an address change (`newaddress`) Jitsi never showed video again and was silent for 17 s, the
  same in every round. Whether that is Jitsi or this arena's wiring of its library is not
  established: do not quote it as Jitsi's recovery.
- ViSQOL is not POLQA or a listening test, and its speech mode is wideband (16 kHz).
- SSIM of flat text stays high when the text is unreadable only in places: read it with `text read`.
- Speech conditions have no tone measures (heard %, gap, delay, join, recovery for sound).
- netem and htb are a model, not a mobile network: no radio scheduling, no carrier NAT.
- Chrome on Linux only; no phones.
- Bitrate caps differ by library (see above), so on clean links the wire rates are not comparable.
  On a narrow link a server that sends a small picture freezes less: every frozen figure in the gap
  list has decoded size and frame rate beside it.
- Janus has no bandwidth estimation of its own in this setup: it forwards what the browser sends.
  That is the product as configured, not an arena limit, but a tuned deployment might do more.
- mediasoup is a library: its signalling and reconnect logic here are the arena's, not the
  project's.
- Jitsi joins through XMPP and Jicofo; its join time includes them, as its users' does.
- Each call shares a 4-core machine with its server and browsers, and with the other lanes' calls.
- Three rounds are few. Where a range is wide, the median says little: read the range.
- `audio delay ms` is what each client chose to buffer. More delay buys more sound heard, so read
  the two together.
- The screen's code is read from its top strip. A screen counted as frozen may be a layer that
  was never sent or never completed; the table does not say which.

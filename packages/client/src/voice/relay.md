# Voice relay protocol

A WebSocket that carries the same voice packets when the media path cannot. The server
authenticates the connection however it likes and forwards only what the sender may publish.

Serve it on a host or port other than the signalling socket. A browser opens one WebSocket at a
time to one address and port, so a relay that shares them makes one of the two sockets wait for
the other: with a 200 ms round trip the picture then arrives about half a second later at the
median, and on lossy links the slowest joins take a second or more longer.

Binary, client to server: one voice packet. Server to client: `u8 length, speaker id (UTF-8), packet`.

The relay socket is open and pinged all the time, so it is ready. A client asks for it when it
is not connected, when the relay itself stalled, or when somebody's voice stopped arriving over
media for an eighth of a second. A sender that starts to relay first repeats its last 0.3 s, which
the media path may have lost; receivers drop what they already have.

A muted speaker and a dead path sound the same. A client stops asking for a quiet speaker only
while media still brings someone else; otherwise it keeps asking, which costs no voice while they
send none, and about a round trip of doubled voice when they resume.

With `red` negotiated the client puts its packet inside the redundant audio and drops the browser's
copies. The media server must add no
copies to such a packet for a listener that runs the channel, so update it first. For one that runs
without the channel it adds copies of the bare Opus frames. It knows one by its own voice and, until
it is heard, by the line `a=x-omnirtc-plain-voice` in its answer, which `MediaConnection` adds when
an audio receiver has no transform: pass answers on unchanged, and call `useReceiver` as soon as the
track is announced.

Text, JSON:

| From | Message | Meaning |
|---|---|---|
| client | `{"type":"ping"}` | answered with `{"type":"pong"}` |
| client | `{"type":"want","relay":true}` | send me other people's voice here |
| server | `{"type":"send_relay","on":true}` | someone wants it: send your packets here too |
| client | `{"type":"report","to":id,"loss":0.1,"burst":2,"queueMs":0}` | how your voice reaches me |
| server | `{"type":"report","from":id,...}` | the same, delivered to the speaker |

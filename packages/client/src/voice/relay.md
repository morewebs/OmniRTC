# Voice relay protocol

A WebSocket that carries the same voice packets when the media path cannot. The server
authenticates the connection however it likes and forwards only what the sender may publish.

Binary, client to server: one voice packet. Server to client: `u8 length, speaker id (UTF-8), packet`.

Text, JSON:

| From | Message | Meaning |
|---|---|---|
| client | `{"type":"ping"}` | answered with `{"type":"pong"}` |
| client | `{"type":"want","relay":true}` | send me other people's voice here |
| server | `{"type":"send_relay","on":true}` | someone wants it: send your packets here too |
| client | `{"type":"report","to":id,"loss":0.1,"burst":2,"queueMs":0}` | how your voice reaches me |
| server | `{"type":"report","from":id,...}` | the same, delivered to the speaker |

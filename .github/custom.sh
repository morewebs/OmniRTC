if [ $SHARD = 1 ]; then
sudo DEBIAN_FRONTEND=noninteractive apt-get install -qy tshark >/dev/null 2>&1
sed -i "s/^  cut: { loss: 100 },/  cut: { loss: 100 },\n  rtt200: { delayMs: 100 },/" bench/arena/lib/conditions.mjs
node - <<'JS'
const fs = require('fs'); const f = 'bench/arena/adapters/omnirtc.js'; let s = fs.readFileSync(f, 'utf8');
s = s.replace("onMessage: (message) => {", "onMessage: (message) => {\n      console.warn(`T ${Date.now()} msg ${message.type}`);");
s = s.replace("function changed(change) {", "function changed(change) {\n    if (change.iceState || change.state || change.streams) console.warn(`T ${Date.now()} change ${change.iceState || change.state || 'streams'}`);");
s = s.replace("socket.connect();", "console.warn(`T ${Date.now()} connect`);\n  socket.connect();\n  const w = setInterval(async () => { const st = await connection?.pc.getStats(); st?.forEach((r) => { if (r.type === 'transport' && r.dtlsState === 'connected') { console.warn(`T ${Date.now()} dtls ${r.tlsVersion} ${r.dtlsRole}`); clearInterval(w); } }); }, 20);");
fs.writeFileSync(f, s);
JS
sudo tcpdump -i any -s 0 -w /tmp/j.pcap 'host 10.2.2.2' >/dev/null 2>&1 &
sleep 2
for c in rtt200 rtt200-loss5; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $SHARD --conditions $c --directions down --contestants omnirtc,livekit >/dev/null 2>&1 || SHARD=1 SHARDS=1 bash bench/arena/run.sh $SHARD --conditions $c --directions down --contestants omnirtc,livekit | tail -20
  cp out/results-r$SHARD-s1.jsonl out/probe-$c.jsonl; done
sudo pkill tcpdump; sleep 1
sudo cp /tmp/j.pcap out/j.pcap; sudo chmod 644 out/j.pcap
tshark -r out/j.pcap -d udp.port==7882,dtls -Y 'stun || dtls || websocket || (tcp.flags.syn==1) || (udp && ip.src==10.99.0.1)' -T fields -e frame.time_epoch -e ip.src -e tcp.srcport -e udp.srcport -e _ws.col.Protocol -e _ws.col.Info -e frame.len 2>/dev/null > out/flights.tsv
tshark -r out/j.pcap -Y websocket -T fields -e frame.time_epoch -e ip.src -e tcp.payload -e websocket.payload -e text 2>/dev/null | cut -c1-600 > out/ws.tsv
node -e '
const fs=require("fs");
for (const c of ["rtt200","rtt200-loss5"]) for (const l of fs.readFileSync(`out/probe-${c}.jsonl`,"utf8").trim().split("\n")) { const r=JSON.parse(l); console.log("ROW",c,r.contestant,"join",r.join_audio_s,r.join_video_s); if(r.contestant==="omnirtc") for (const m of r.messages) if(/T \d/.test(m)) console.log(" ",m.slice(0,120)); }'
wc -l out/flights.tsv
else
  for c in outage5 newaddress; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $SHARD --conditions $c --directions up,down --contestants omnirtc >build.txt 2>&1 || tail -30 build.txt
  node -e 'for(const l of require("fs").readFileSync(process.argv[1],"utf8").trim().split("\n")){const x=JSON.parse(l);console.log("REC",x.condition,x.direction,x.round,x.recovery_audio_s,x.recovery_video_s,x.screen_frozen_pct.toFixed(0),x.video_frozen_pct.toFixed(0),x.audio_heard_pct.toFixed(1))}' out/results-r$SHARD-s1.jsonl; cp out/results-r$SHARD-s1.jsonl out/rec-$c.jsonl; done
fi

sed -i "s/measureMs: 30_000, ...CONDITIONS\[name\]/measureMs: 5_000, ...CONDITIONS[name]/" bench/arena/lib/conditions.mjs
SHARD=1 SHARDS=1 bash bench/arena/run.sh 1 --conditions rtt200-loss5,clean,rtt200-loss5 --directions down,up --contestants omnirtc,omnirtc-voice >build.txt 2>&1 || tail -30 build.txt
grep -E "^error|warning: unused" -A8 build.txt | head -20
node -e 'const fs=require("fs");for(const f of fs.readdirSync("out").filter(f=>/results.*jsonl/.test(f)))for(const l of fs.readFileSync("out/"+f,"utf8").trim().split("\n")){const r=JSON.parse(l);console.log(r.contestant,r.condition,r.direction,"sound",r.join_audio_s,"picture",r.join_video_s,r.error||"")}'

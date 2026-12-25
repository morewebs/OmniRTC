spec=(x "rtt200-loss5 down livekit" "rtt200-loss5 up livekit" "rtt200-loss5 up mediasoup" "rtt200-loss5 down mediasoup")
read c d who <<<"${spec[$SHARD]}"
SHORT=1 node bench/arena/join-probe.cjs || exit 1
list=$(printf "$c,%.0s" $(seq 40)); list=${list%,}
SHARD=1 SHARDS=1 bash bench/arena/run.sh 1 --conditions $list --directions $d --contestants $who >build.txt 2>&1 || tail -30 build.txt
node -e 'for(const l of require("fs").readFileSync("out/results-r1-s1.jsonl","utf8").trim().split("\n")){const x=JSON.parse(l);console.log("JOIN","riv",x.condition,x.direction,x.contestant,x.join_audio_s,x.join_video_s,x.error||"")}'

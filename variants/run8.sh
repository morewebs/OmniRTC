# A slow sender: the speaker's whole browser held to a share of one core, camera and screen on. One share per machine.
bash variants/vp8.sh
q=40%; [ "$SHARD" = 2 ] && q=25%
SPEAKER_CPU_QUOTA=$q LANES=1 SHARD=1 SHARDS=1 ROUNDS="1 2 3" timeout 2400 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-vp8,jitsi --directions up --conditions clean,1mbit 2>&1 | grep -iE "error|fail|took|engine" | tail -10
echo "speaker quota $q"; mv out out-q${q%\%}; mkdir out; mv out-q* out/

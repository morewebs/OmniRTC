# Final with the camera commits (omnirtc), the AV1 camera on top of the AV1 screen (omnirtc-base), LiveKit and Jitsi.
C=$(for r in 40 80 120 200; do printf 'rtt%s,' $r; for l in 10 20 30; do printf 'loss%s-rtt%s,' $l $r; done; done)
SHARDS=6 ROUNDS="1 2 3 4 5" timeout 3000 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-base,livekit,jitsi --directions down --conditions ${C%,} 2>&1 | grep -iE "error|fail|took|engine" | tail -20
ls out

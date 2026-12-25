# AV1 camera (omnirtc) against the same engine with the camera in VP8, and Jitsi.
bash variants/vp8.sh
SHARDS=5 ROUNDS="1 2 3 4 5" timeout 2700 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-vp8,jitsi --conditions clean,loss10,loss20,loss30,burst,1mbit,300kbit,300kbit-loss10,step 2>&1 | grep -iE "error|fail|took|engine|selfcheck cpu" | tail -20
ls out

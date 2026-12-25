# Narrow uplink: the camera's share of the estimate beside the screen. Same machines, same run.
for v in eq:medium high:high; do n=${v%:*}; mkdir -p variants/$n; cp -r packages/client/src variants/$n/; sed -i "s/tune(p.encodings, cameraLadder(this.tracks.video), this.layered);/&\n      p.encodings[0].priority = '${v#*:}';/" variants/$n/src/connection/media.js; grep -c "priority = '${v#*:}'" variants/$n/src/connection/media.js; done
SHARDS=6 ROUNDS="1 2 3 4 5 6" timeout 2350 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-eq,omnirtc-high --directions up --conditions clean,1mbit,300kbit,300kbit-loss10,step,burst 2>&1 | grep -iE "error|fail|took|engine|selfcheck cpu" | tail -20
ls out

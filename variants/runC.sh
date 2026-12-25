# Where the large picture is kept: final (omnirtc-base) against the camera commits (omnirtc).
SHARDS=4 ROUNDS="1 2 3 4 5 6" timeout 2400 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-base --directions down --conditions loss20-rtt40,loss20-rtt80,loss20-rtt120,loss30-rtt40,loss30-rtt80,burst-rtt80 2>&1 | grep -iE "error|fail|took|engine" | tail -20
ls out

#!/bin/bash
# SHARD picks the cells; arms alternate on one machine. Only the client file differs between arms
# (the server change is inert for a browser that offers VP8 first).
case "$SHARD" in
  1) C=clean,1mbit,loss20 ;;
  2) C=300kbit,300kbit-loss10 ;;
  3) C=loss30,step ;;
esac
M=packages/client/src/connection/media.js
for r in 1 2 3 4 5 6 7 8; do
  for a in 1:base 2:av1 3:caps; do
    (( SECONDS > 2000 )) && break 2
    cp bench/sharp-arms/${a#*:}.js $M
    echo "ROUND $r arm ${a#*:}"
    LANES=3 SHARD=1 SHARDS=1 bash bench/arena/run.sh $r${a%:*} --contestants omnirtc --conditions $C --directions down,up > out/log-$r-${a#*:}.txt 2>&1 || tail -20 out/log-$r-${a#*:}.txt
    cp bench/sharp-arms/base.js $M
    mkdir -p out/${a#*:}; mv out/results-r$r${a%:*}-* out/${a#*:}/ 2>/dev/null
    echo "after ${a#*:} $SECONDS s"
  done
done

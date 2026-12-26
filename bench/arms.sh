#!/bin/bash
# The three arms in turn on one machine, two rounds per shard: bash bench/arms.sh
set -uo pipefail
ARMS=(a b c); KEEP=$PWD/keep
for r in $((2 * SHARD - 1)) $((2 * SHARD)); do
  for i in 0 1 2; do
    arm=${ARMS[$(((r + i) % 3))]}
    bash bench/arena/swap-engine.sh arms/$arm >/dev/null || exit 1
    find crates -name '*.rs' -exec touch {} +
    SHARD=1 SHARDS=1 bash bench/arena/run.sh "$r" --conditions heal-300kbit,heal-dips,300kbit,1mbit --directions up --contestants omnirtc | grep -v '^HEAL'
    mkdir -p "$KEEP/$arm"; mv out/results-r$r-s1.jsonl "$KEEP/$arm/r$r.jsonl" || echo "no results for $arm round $r"
    cp -r "$KEEP/." out/
  done
done

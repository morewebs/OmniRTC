#!/bin/bash
# Both arms in turn on one machine, three rounds per shard.
set -uo pipefail
ARMS=(a b); KEEP=$PWD/keep
for r in $((3 * SHARD - 2)) $((3 * SHARD - 1)) $((3 * SHARD)); do
  for i in 0 1; do
    arm=${ARMS[$(((r + i) % 2))]}
    bash bench/arena/swap-engine.sh arms/$arm >/dev/null || exit 1
    find crates -name '*.rs' -exec touch {} +
    SHARD=1 SHARDS=1 bash bench/arena/run.sh "$r" --conditions heal-300kbit,heal-dips,300kbit,300kbit-loss10,1mbit --directions down --contestants omnirtc | grep -v '^HEAL'
    mkdir -p "$KEEP/$arm"; mv out/results-r$r-s1.jsonl "$KEEP/$arm/r$r.jsonl" || echo "no results for $arm round $r"
    cp -r "$KEEP/." out/
  done
done

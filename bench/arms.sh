#!/bin/bash
# Both arms alternating on one machine, each built once in its own copy; eleven rounds per shard.
set -uo pipefail
ROOT=$PWD; KEEP=$ROOT/keep; mkdir -p out
for arm in a b; do
  mkdir -p "$HOME/arm-$arm"; tar cf - --exclude=./arms --exclude=./out --exclude=./keep --exclude=./target . | tar xf - -C "$HOME/arm-$arm"
  (cd "$HOME/arm-$arm" && bash bench/arena/swap-engine.sh "$ROOT/arms/$arm" >/dev/null) || exit 1
done
for r in $(seq $((11 * SHARD - 10)) $((11 * SHARD))); do
  for i in 0 1; do
    arm=$([ $(((r + i) % 2)) = 0 ] && echo a || echo b)
    (cd "$HOME/arm-$arm" && SHARD=1 SHARDS=1 bash bench/arena/run.sh "$r" --conditions 300kbit-burst15,300kbit-burst32,1mbit-burst64 --directions down --contestants omnirtc | grep -v "^ *$" | grep "down omnirtc")
    mkdir -p "$KEEP/$arm"; mv "$HOME/arm-$arm/out/results-r$r-s1.jsonl" "$KEEP/$arm/r$r.jsonl" || echo "no results for $arm round $r"
    cp -r "$KEEP/." out/
  done
done

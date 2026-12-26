#!/bin/bash
# Two rounds per shard of the downlink, with every feedback recorded.
set -uo pipefail
for r in $((2 * SHARD - 1)) $((2 * SHARD)); do
  SHARD=1 SHARDS=1 bash bench/arena/run.sh "$r" --conditions heal-300kbit,heal-dips,300kbit,300kbit-loss10,80kbit,burst,jitter,clean --directions down --contestants omnirtc | grep -v '^HEAL'
done

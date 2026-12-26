#!/bin/bash
# On a CI machine, from the repository root: fetch the pinned pieces, build, run one shard.
#   bash bench/arena/run.sh <round> [run.mjs options]
# SHARD (1..n, set by the runner) and SHARDS choose this machine's part.
set -euo pipefail
ROUND=${1:-1}; shift || true
ROOT=$(pwd); DEPS=$HOME/arena-deps; OUT=$ROOT/out; mkdir -p "$DEPS/vendor" "$OUT"
LIVEKIT=1.14.1
command -v ethtool >/dev/null || sudo apt-get install -qy ethtool >/dev/null
( cp bench/arena/package.json "$DEPS/"; cd "$DEPS"; npm install --no-audit --no-fund --loglevel=error
  cp node_modules/livekit-client/dist/livekit-client.umd.js vendor/
  echo "window.mediasoupClient = require('mediasoup-client');" > ms-entry.js
  npx --no-install esbuild ms-entry.js --bundle --format=iife --outfile=vendor/mediasoup-client.js --log-level=warning
  npm ls --depth=0 > "$OUT/versions.txt" )
( cd "$DEPS"
  base=https://github.com/livekit/livekit/releases/download/v$LIVEKIT
  curl -sSfLO $base/livekit_${LIVEKIT}_linux_amd64.tar.gz; curl -sSfLO $base/checksums.txt
  grep " livekit_${LIVEKIT}_linux_amd64.tar.gz\$" checksums.txt | sha256sum -c --quiet
  # The archive's one program, saved as `livekit`.
  tar xzf livekit_${LIVEKIT}_linux_amd64.tar.gz --wildcards '*-server' && mv ./*-server livekit )
# The engine's own lock file first, so both build the same versions of what they share.
( cd bench/arena/servers/omnirtc; cp "$ROOT/Cargo.lock" Cargo.lock; cargo build --release -q; cp target/release/arena-omnirtc "$DEPS/" )
ENGINE=$(find crates packages/client/src -type f | LC_ALL=C sort | xargs cat | sha256sum | cut -c1-12)
{ echo "engine $ENGINE"; echo "livekit $LIVEKIT"; google-chrome --version; uname -r; nproc; } >> "$OUT/versions.txt"
cat "$OUT/versions.txt"
node --test bench/arena/lib/analyze.test.js bench/arena/lib/healing.test.js >/dev/null
sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$DEPS" ARENA_ENGINE="$ENGINE" node bench/arena/run.mjs --round "$ROUND" --shard "${SHARD:-1}/${SHARDS:-1}" --out "$OUT" "$@"
sudo chown -R "$(id -u):$(id -g)" "$OUT"

#!/bin/bash
# On a CI machine, from the repository root: fetch the pinned pieces, build, run one shard.
#   bash bench/arena/run.sh <round> [run.mjs options]
# SHARD (1..n, set by the runner) and SHARDS choose this machine's part.
set -euo pipefail
ROUND=${1:-1}; shift || true
ROOT=$(pwd); DEPS=$HOME/arena-deps; OUT=$ROOT/out; mkdir -p "$DEPS/vendor" "$OUT"
LIVEKIT=1.14.1
# Built beside the fetching below, which saves a minute on every machine.
# The engine's own lock file first, so both build the same versions of what they share.
( cd bench/arena/servers/omnirtc; cp "$ROOT/Cargo.lock" Cargo.lock; cargo build --release -q; cp target/release/arena-omnirtc "$DEPS/" ) &
building=$!
( cd variants/base-engine/bench/arena/servers/omnirtc; cp "$ROOT/variants/base-engine/Cargo.lock" Cargo.lock; cargo build --release -q; cp target/release/arena-omnirtc "$DEPS/arena-omnirtc-base" ) &
building_base=$!
command -v ethtool >/dev/null || sudo apt-get install -qy ethtool >/dev/null
command -v tesseract >/dev/null || sudo apt-get install -qy tesseract-ocr >/dev/null || { sudo apt-get update -qq; sudo apt-get install -qy tesseract-ocr >/dev/null; }
VISQOL=3.8.0
python3 -m venv "$DEPS/py" && "$DEPS/py/bin/pip" install -q "visqol-python[lattice]==$VISQOL"
export PATH="$DEPS/py/bin:$PATH" 
( cp bench/arena/package.json "$DEPS/"; cd "$DEPS"; npm install --no-audit --no-fund --loglevel=error
  cp node_modules/livekit-client/dist/livekit-client.umd.js vendor/
  echo "window.mediasoupClient = require('mediasoup-client');" > ms-entry.js
  npx --no-install esbuild ms-entry.js --bundle --format=iife --outfile=vendor/mediasoup-client.js --log-level=warning
  npm ls --depth=0 > "$OUT/versions.txt" )
bash bench/arena/lib/speech.sh "$DEPS/vendor/speech.wav"
( cd "$DEPS"
  base=https://github.com/livekit/livekit/releases/download/v$LIVEKIT
  curl -sSfLO $base/livekit_${LIVEKIT}_linux_amd64.tar.gz; curl -sSfLO $base/checksums.txt
  grep " livekit_${LIVEKIT}_linux_amd64.tar.gz\$" checksums.txt | sha256sum -c --quiet
  # The archive's one program, saved as `livekit`.
  tar xzf livekit_${LIVEKIT}_linux_amd64.tar.gz --wildcards '*-server' && mv ./*-server livekit )
wanted() { [[ " $ARGS " != *" --contestants"* || " $ARGS " == *"$1"* ]]; }
ARGS="$*"
# Janus compiles while Jitsi installs.
if wanted janus; then
  cp "$DEPS/node_modules/webrtc-adapter/out/adapter.js" "$DEPS/vendor/adapter.js"
  bash bench/arena/janus/build.sh deps
  bash bench/arena/janus/build.sh "$DEPS/janus" >> "$DEPS/janus.version" &
  compiling=$!
fi
if wanted jitsi; then bash bench/arena/jitsi/install.sh "$DEPS/vendor" >> "$OUT/versions.txt"; fi
if wanted janus; then wait "$compiling"; cat "$DEPS/janus.version" >> "$OUT/versions.txt"; fi
wait "$building"
wait "$building_base"
ENGINE=$(find crates packages/client/src -type f | LC_ALL=C sort | xargs cat | sha256sum | cut -c1-12)
{ echo "engine $ENGINE"; echo "livekit $LIVEKIT"; echo "visqol-python $VISQOL"; tesseract --version 2>&1 | head -1; sha256sum "$DEPS/vendor/speech.wav" | cut -c1-16; google-chrome --version; uname -r; nproc; } >> "$OUT/versions.txt"
cat "$OUT/versions.txt"
node --test bench/arena/lib/analyze.test.js >/dev/null
arena() { sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$DEPS" ARENA_ENGINE="$ENGINE" SPEAKER_CPU_QUOTA="${SPEAKER_CPU_QUOTA:-}" node bench/arena/run.mjs "$@"; }
arena --selfcheck
echo "setup took $SECONDS s"
# Two-party calls side by side: LANES of them, each with its own namespaces (network, and a private
# /run/netns and /sys so that the same names do not collide). Lane 0 is the machine's own, for
# Jitsi's services. The rooms then run one at a time: seven browsers need the whole machine.
LANES=${LANES:-3}
failed=0
# lanes <how many> <rooms: skip or only> <name of the logs> [run.mjs options]
lanes() {
  local count=$1 rooms=$2 name=$3 lane pids=()
  shift 3
  for ((lane = 0; lane < count; lane++)); do
    run=(node bench/arena/run.mjs --round "$ROUND" --shard "${SHARD:-1}/${SHARDS:-1}" --lane "$lane/$count" --rooms "$rooms" --out "$OUT" "$@")
    if ((lane > 0)); then
      run=(unshare --net --mount --propagation private sh -c 'mount -t tmpfs tmpfs /run/netns && mount -t sysfs sysfs /sys && ip link set lo up && exec "$@"' lane "${run[@]}")
    fi
    # To a file and under a hard limit, so that a lane that hangs still ends and leaves its log.
    sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$DEPS" ARENA_ENGINE="$ENGINE" SPEAKER_CPU_QUOTA="${SPEAKER_CPU_QUOTA:-}" timeout -s KILL "${LANE_LIMIT:-2100}" "${run[@]}" > "$OUT/$name-$lane.log" 2>&1 &
    pids+=($!)
  done
  for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
  for ((lane = 0; lane < count; lane++)); do echo "--- $name $lane"; grep -v '^not served' "$OUT/$name-$lane.log" || true; done
}
for ROUND in ${ROUNDS:-$ROUND}; do lanes "$LANES" skip lane "$@"; done
lanes 1 only room "$@"
echo "setup and calls took $SECONDS s"
((failed == 0)) || { echo "a lane failed"; exit 1; }
sudo chown -R "$(id -u):$(id -g)" "$OUT"

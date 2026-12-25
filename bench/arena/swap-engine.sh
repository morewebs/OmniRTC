#!/bin/bash
# Put another copy of the engine under test: bash bench/arena/swap-engine.sh <path to that copy>
# Replaces crates/, packages/client/ and the Cargo files here; bench/arena stays as it is.
set -euo pipefail
SRC=$(cd "${1:?usage: swap-engine.sh <engine copy>}" && pwd)
cd "$(dirname "$0")/../.."
[ -d "$SRC/crates/omnirtc-sfu" ] && [ -d "$SRC/packages/client/src" ] || { echo "not an engine copy: $1"; exit 1; }
[ "$SRC" != "$(pwd)" ] || { echo "that is this copy"; exit 1; }
rm -rf crates packages/client
mkdir -p packages
( cd "$SRC"; tar cf - --exclude=target --exclude=node_modules crates packages/client Cargo.toml Cargo.lock ) | tar xf -
echo "engine replaced. Next round's results carry its new hash."

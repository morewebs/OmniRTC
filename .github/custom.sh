# One arm per machine: 1 AV1 as built, 2 resends not held to a share of what is sent.
if [ "$SHARD" = 2 ]; then
  sed -i 's/^    video: 0.40,/    video: 8.0,/; s/^    total: 0.50,/    total: 8.0,/' crates/omnirtc-core/src/repair.rs; grep -n "8.0" crates/omnirtc-core/src/repair.rs
fi
SHARD=1 SHARDS=1 LANES=3 bash bench/arena/run.sh 10 --conditions loss20,loss30,step --directions down --contestants omnirtc
sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round 11 --shard 1/1 --out out --conditions loss20,loss30,step --directions down --contestants omnirtc || echo "round 11 failed"
sudo chown -R "$(id -u):$(id -g)" out

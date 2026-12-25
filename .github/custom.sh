# One arm per machine: 1 AV1 as built, 2 the client sends VP8, 3 no estimate floor for parity.
case $SHARD in
  2) sed -i "s/this.layered ? screenCodecs() : \['vp8', 'rtx'\]/['vp8', 'rtx']/" packages/client/src/connection/media.js; grep -n "preferCodecs(this.shareTx" packages/client/src/connection/media.js ;;
  3) sed -i "s/^const EMERGENCY_PARITY_FROM: u64 = 1_200_000;/const EMERGENCY_PARITY_FROM: u64 = 0;/" crates/omnirtc-sfu/src/room.rs; grep -n "^const EMERGENCY_PARITY_FROM" crates/omnirtc-sfu/src/room.rs ;;
esac
SHARD=1 SHARDS=1 LANES=3 bash bench/arena/run.sh 10 --conditions loss20,loss30 --directions down --contestants omnirtc
sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round 11 --shard 1/1 --out out --conditions loss20,loss30 --directions down --contestants omnirtc || echo "round 11 failed"
sudo chown -R "$(id -u):$(id -g)" out

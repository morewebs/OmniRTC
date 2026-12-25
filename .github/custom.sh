RIVALS=1
C=500kbit,500kbit-loss10,700kbit
R=$SHARD; SHARD=1 SHARDS=1 bash bench/arena/run.sh $R --conditions $C --directions down --contestants omnirtc
for r in 1 2; do sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((SHARD+5*r)) --shard 1/1 --out out --conditions $C --directions down --contestants omnirtc; done
[ -n "$RIVALS" ] && sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((SHARD+20)) --shard 1/1 --out out --conditions $C --directions down --contestants livekit,mediasoup
sudo chown -R "$(id -u):$(id -g)" out

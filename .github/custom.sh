R=$((SHARD*10+70))
SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $R --conditions loss20,loss30 --directions up --contestants omnirtc
sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+1)) --shard 1/1 --out out --conditions loss20,loss30 --directions up --contestants omnirtc || echo "round failed"
sudo chown -R "$(id -u):$(id -g)" out

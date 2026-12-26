R=$((SHARD*10+500))
SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $R --conditions step --directions down --contestants omnirtc
for r in 1 2 3; do
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+r)) --shard 1/1 --out out --conditions step,300kbit-loss10 --directions down --contestants omnirtc || echo "round failed"
done
sudo chown -R "$(id -u):$(id -g)" out

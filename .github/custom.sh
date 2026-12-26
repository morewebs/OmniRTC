R=$((SHARD*10+400))
SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $R --conditions 300kbit-loss10,500kbit-loss10,300kbit,500kbit,loss20 --directions down --contestants omnirtc
for r in 1 2 3; do
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+r)) --shard 1/1 --out out --conditions 300kbit-loss10,500kbit-loss10,300kbit,500kbit,loss20 --directions down --contestants omnirtc || echo "round failed"
done
sudo chown -R "$(id -u):$(id -g)" out

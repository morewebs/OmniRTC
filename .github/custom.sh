R=$((SHARD*10+600))
SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $R --conditions loss30 --directions up --contestants omnirtc
for r in 1 2 3 4 5 6 7; do
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+r)) --shard 1/1 --out out --conditions loss30 --directions up --contestants omnirtc || echo "round failed"
done
sudo chown -R "$(id -u):$(id -g)" out

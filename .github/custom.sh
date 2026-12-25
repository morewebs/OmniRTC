SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh 40 --conditions step --directions down --contestants omnirtc
for r in 41 42 43 44 45; do
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $r --shard 1/1 --out out --conditions step --directions down --contestants omnirtc || echo "round $r failed"
done
sudo chown -R "$(id -u):$(id -g)" out

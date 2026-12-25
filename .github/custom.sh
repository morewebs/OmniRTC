SHARD=$SHARD SHARDS=8 bash bench/arena/run.sh 1 --conditions burst,loss20 --contestants omnirtc
for r in 2 3 4 5 6; do sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $r --shard $SHARD/8 --out out --conditions burst,loss20 --contestants omnirtc; done
sudo chown -R "$(id -u):$(id -g)" out

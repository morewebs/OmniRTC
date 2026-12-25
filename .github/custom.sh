if [ $((SHARD%2)) = 1 ]; then C=300kbit; else C=300kbit-loss10; fi
SHARD=1 SHARDS=1 bash bench/arena/run.sh 1 --conditions $C --directions up --contestants omnirtc
for r in 2 3; do sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $r --shard 1/1 --out out --conditions $C --directions up --contestants omnirtc; done
sudo chown -R "$(id -u):$(id -g)" out

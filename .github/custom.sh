C=300kbit,300kbit-loss10,500kbit,500kbit-loss10,700kbit
R=$SHARD; SHARD=1 SHARDS=1 bash bench/arena/run.sh $R --conditions $C --directions down --contestants omnirtc
sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+10)) --shard 1/1 --out out --conditions $C --directions down --contestants omnirtc
sudo chown -R "$(id -u):$(id -g)" out

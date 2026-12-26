R=$((SHARD*10+300))
SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $R --conditions loss30,300kbit-loss10 --directions down --contestants omnirtc
for x in "0 up loss20,loss30" "1 down loss30,300kbit-loss10" "1 up loss20,loss30" "2 down loss30,300kbit-loss10" "2 up loss20,loss30" "3 down loss30,300kbit-loss10" "3 up loss20,loss30"; do
  set -- $x
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+$1)) --shard 1/1 --out out --conditions $3 --directions $2 --contestants omnirtc || echo "round $1 failed"
done
sudo chown -R "$(id -u):$(id -g)" out

# Two rounds on each of three machines: six calls of every cell, ours and Jitsi side by side.
R=$((SHARD*10+40))
SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $R --conditions step,loss20,loss30 --directions down --contestants omnirtc,jitsi
for x in "0 up loss20,loss30" "1 down step,loss20,loss30" "1 up loss20,loss30"; do
  set -- $x
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+$1)) --shard 1/1 --out out --conditions $3 --directions $2 --contestants omnirtc,jitsi || echo "round $1 $2 failed"
done
sudo chown -R "$(id -u):$(id -g)" out

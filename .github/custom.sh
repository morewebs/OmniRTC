D=300kbit,300kbit-loss10,500kbit,500kbit-loss10,700kbit,clean,loss10,loss20,loss30,burst,1mbit,step
U=300kbit,1mbit,loss10,loss20,loss30
# Two rounds on each of three machines: six calls of every cell.
R=$((SHARD*10))
SHARD=1 SHARDS=1 bash bench/arena/run.sh $R --conditions $D --directions down --contestants omnirtc
for x in "1 down $D" "2 up $U" "3 up $U"; do
  set -- $x
  sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" node bench/arena/run.mjs --round $((R+$1)) --shard 1/1 --out out --conditions $3 --directions $2 --contestants omnirtc || echo "round $1 failed"
done
sudo chown -R "$(id -u):$(id -g)" out

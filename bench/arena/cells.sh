set -e
CELLS=("80kbit up" "80kbit down" "300kbit-loss10 up" "300kbit-loss10 down" "300kbit down" "300kbit up" "clean down" "clean up" "loss20 down" "newaddress up")
set -- ${CELLS[$((SHARD-1))]}
for r in 1 2 3; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --conditions $1 --directions $2; done

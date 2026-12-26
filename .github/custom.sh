A=$(( (SHARD-1)%2+1 )); R=$(( (SHARD-1)/2*5+40 ))
[ $A = 2 ] && { node screenfix.mjs || exit 1; }
echo "arm $A"; git diff --stat | tail -1
for r in 1 2 3 4 5; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $((R+r)) --contestants omnirtc --conditions 300kbit --directions down; done

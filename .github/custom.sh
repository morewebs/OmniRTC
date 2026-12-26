A=$(( (SHARD-1)%2+1 )); R=$(( (SHARD-1)/2*4 ))
[ $A = 2 ] && { git apply none.patch || exit 1; }
echo "arm $A"; git diff --stat | tail -1
for r in 1 2 3 4; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $((R+r)) --contestants omnirtc --conditions 300kbit,300kbit-loss10,step --directions up; done

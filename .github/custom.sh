A=$(( (SHARD-1)%2+1 )); R=$(( (SHARD-1)/2*4 ))
[ $A = 2 ] && { git apply old.patch || exit 1; }
echo "arm $A"; git diff --stat | tail -1
for r in 1 2 3 4; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $((R+r)) --contestants omnirtc --conditions heal-300kbit,heal-dips --directions up | grep -v '^HEAL'; done

ARM=$(( (SHARD-1)%3+1 )); R=$(( (SHARD-1)/3+1 )); F=crates/omnirtc-core/src/request.rs
case $ARM in 1) U=0;; *) U=128_000;; esac
sed -i "s/^const SMALL_STREAM_BYTES: usize = .*/const SMALL_STREAM_BYTES: usize = $U;/" $F
[ $ARM = 3 ] && sed -i "s/FLOOR_BYTES).max(least);/FLOOR_BYTES).max(least.min(received + FLOOR_BYTES));/" $F
grep -hE "^const SMALL|max\(least" $F; echo "arm $ARM round $R"
SHARD=1 SHARDS=1 bash bench/arena/run.sh $R --contestants omnirtc --conditions 1mbit,300kbit,80kbit,300kbit-loss10,loss30,step --directions up
SHARD=1 SHARDS=1 bash bench/arena/run.sh $((R+4)) --contestants omnirtc --conditions 1mbit,300kbit,300kbit-loss10,loss30 --directions up

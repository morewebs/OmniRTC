A=$(( (SHARD-1)%2+1 )); R=$(( (SHARD-1)/2*4 ))
node hold.mjs cap 3000 || exit 1
[ $A = 2 ] && { sed -i 's/HOLD_FOR \* 2)/HOLD_FOR * 4 \/ 3)/' crates/omnirtc-sfu/src/room.rs; grep -c 'HOLD_FOR \* 4 / 3' crates/omnirtc-sfu/src/room.rs || exit 1; }
echo "arm $A"
for r in 1 2 3 4; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $((R+r)) --contestants omnirtc --conditions 300kbit,300kbit-loss10 --directions down; done

ARM=$(( (SHARD-1)%3+1 )); R=$(( (SHARD-1)/3*2+1 ))
case $ARM in 2) git apply -R late.patch || exit 1;; 3) git apply pile.patch || exit 1;; esac
git status --short | head; echo "arm $ARM round $R"
for r in $R $((R+1)); do SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --contestants omnirtc --conditions step,300kbit,300kbit-loss10,burst --directions down; done

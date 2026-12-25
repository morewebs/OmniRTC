# The final commits, every camera cell. Shard 1 down, shard 2 up.
D=down; ((SHARD%2==0)) && D=up
SHARD=1 SHARDS=1 ROUNDS="1 2 3 4 5" timeout 2350 bash bench/arena/run.sh 1 --contestants omnirtc --directions $D --conditions clean,loss10,loss20,loss30,burst,1mbit,300kbit,300kbit-loss10,step 2>&1 | grep -iE "error|fail|took|engine" | tail -20
mkdir -p out && for f in out/results-r*.jsonl; do mv $f ${f/results-/results-v6-$D-}; done; ls out | wc -l

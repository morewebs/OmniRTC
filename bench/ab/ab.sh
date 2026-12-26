# bench/ab/ab.sh <pairs> <conditions> <arm dirs...>: arms alternate on this machine
P=$1; C=$2; shift 2; mkdir -p ab-out
for r in $(seq $P); do
  order="$*"; [ $((r%2)) = 0 ] && order=$(echo "$*" | tr ' ' '\n' | tac)
  for a in $order; do
    cp -r bench/ab/$a/. . && find crates -name '*.rs' -newer Cargo.toml -exec touch {} +
    rm -rf out/*.jsonl
    SHARD=1 SHARDS=1 bash bench/arena/run.sh $((r+SHARD*10)) --contestants omnirtc --conditions $C --directions down > ab-out/$a-$r.log 2>&1
    cat out/*.jsonl > ab-out/$a-$r.jsonl
    grep -h "down omnirtc:" ab-out/$a-$r.log | sed "s/^/$a /"
  done
done
cp ab-out/* out/

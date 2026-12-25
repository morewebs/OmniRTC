export SHARDS=1; for R in $((SHARD+6)) $((SHARD+12)); do SHARD=1 bash bench/arena/run.sh $R --directions down --contestants omnirtc --conditions 300kbit,300kbit-loss10; done

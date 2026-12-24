export SHARDS=1; for R in $SHARD $((SHARD+4)) $((SHARD+8)); do SHARD=1 bash bench/arena/run.sh $R --conditions 300kbit,300kbit-loss10 --directions up --contestants omnirtc; done

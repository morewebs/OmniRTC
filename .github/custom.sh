export SHARDS=1; R=$((SHARD+3)); SHARD=1 bash bench/arena/run.sh $R --conditions 300kbit,300kbit-loss10,outage5 --directions down --contestants omnirtc

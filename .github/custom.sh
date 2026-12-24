export SHARDS=1; R=$((SHARD+3)); SHARD=1 bash bench/arena/run.sh $R --conditions 1mbit --directions down --contestants omnirtc

R=$(( (SHARD-1)/4+1 )); K=$(( (SHARD-1)%4+1 ))
SHARD=$K SHARDS=4 bash bench/arena/run.sh $R --contestants omnirtc

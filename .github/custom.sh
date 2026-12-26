for r in 91 92; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --contestants omnirtc --conditions step --directions down; done

S=$SHARD; SHARD=1 SHARDS=1 ROUNDS=4 bash bench/arena/run.sh $((S*4-3)) --contestants omnirtc,omnirtc-b,omnirtc-c,jitsi --conditions 300kbit --directions up

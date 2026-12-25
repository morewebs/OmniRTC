S=$SHARD; SHARD=1 SHARDS=1 ROUNDS=2 bash bench/arena/run.sh $((S*2-1)) --contestants omnirtc,omnirtc-h100,omnirtc-h80,omnirtc-h40,janus,livekit --conditions burst,speech-burst

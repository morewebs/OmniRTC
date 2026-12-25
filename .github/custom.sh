R=$(( (SHARD-1)/2+1 )); K=$(( (SHARD-1)%2+1 ))
SHARD=$K SHARDS=2 bash bench/arena/run.sh $R --contestants omnirtc,livekit,mediasoup,janus,jitsi --conditions step,burst,1mbit,loss30,duplex-loss10-1mbit

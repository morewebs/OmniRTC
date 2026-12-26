R=$(( (SHARD-1)/4+1 )); K=$(( (SHARD-1)%4+1 ))
SHARD=$K SHARDS=4 bash bench/arena/run.sh $R --contestants omnirtc,livekit,mediasoup,janus,jitsi --conditions step,burst,1mbit,loss30,duplex-loss10-1mbit,clean,loss20,300kbit,300kbit-loss10,jitter

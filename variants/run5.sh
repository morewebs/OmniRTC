# What Jitsi sends on a narrow uplink.
SHARD=1 SHARDS=1 ROUNDS="1 2 3" timeout 2000 bash bench/arena/run.sh 1 --contestants jitsi --directions up --conditions clean,1mbit,300kbit 2>&1 | grep -iE "error|fail|took|engine|jitsi" | tail -20
ls out

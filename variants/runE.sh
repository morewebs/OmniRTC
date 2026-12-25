# The speaker's browser held to a quarter of one core: VP8 camera (omnirtc), AV1 camera with its rule (omnirtc-base).
SPEAKER_CPU_QUOTA=25% LANES=1 SHARD=1 SHARDS=1 ROUNDS="1 2 3 4 5" timeout 2400 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-base --directions up --conditions clean,1mbit 2>&1 | grep -iE "error|fail|took|engine" | tail -10

# The rule for slow senders at a quarter of a core.
SPEAKER_CPU_QUOTA=25% LANES=1 SHARD=1 SHARDS=1 ROUNDS="1 2 3 4 5" timeout 2400 bash bench/arena/run.sh 1 --contestants omnirtc --directions up --conditions clean,1mbit 2>&1 | grep -iE "error|fail|took|engine" | tail -10

set -e
C=omnirtc-voice-nochan,omnirtc-voice-nochanmic
CONDS=(loss10 loss30 burst 80kbit 300kbit-loss10)
c=${CONDS[$((SHARD-1))]}
for r in 1 2 3; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --conditions $c --directions down --contestants $C; done
# The server as it was before the port.
cp bench/arena/base-rs/red.rs crates/omnirtc-core/src/red.rs
cp bench/arena/base-rs/peer.rs bench/arena/base-rs/room.rs bench/arena/base-rs/tests.rs crates/omnirtc-sfu/src/
for r in 11 12 13; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --conditions $c --directions down --contestants $C; done

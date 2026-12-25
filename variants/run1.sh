# Shards: odd = down, even = up. 1,2 as before; 3,4 new ladder; 5,6 new ladder and large pictures under loss.
D=down; ((SHARD%2==0)) && D=up
V=$(((SHARD-1)/2))
((V==0)) && cp variants/media.base.js packages/client/src/connection/media.js
if ((V==2)); then
  sed -i 's/^const LOSSY_FROM: f32 = 0.15;/const LOSSY_FROM: f32 = 0.45;/; s/^const LOSSY_UNTIL: f32 = 0.08;/const LOSSY_UNTIL: f32 = 0.35;/' crates/omnirtc-sfu/src/room.rs
  sed -i 's/^const HEAVY: (f64, f64) = (0.15, 0.08);/const HEAVY: (f64, f64) = (0.45, 0.35);/' crates/omnirtc-core/src/request.rs
fi
SHARD=1 SHARDS=1 ROUNDS="1 2 3 4 5" timeout 2350 bash bench/arena/run.sh 1 --contestants omnirtc --directions $D --conditions clean,loss10,loss20,loss30,burst,1mbit,300kbit,300kbit-loss10,step 2>&1 | grep -iE "error|fail|took|engine" | tail -20
mkdir -p out && for f in out/results-r*.jsonl; do mv $f ${f/results-/results-v$V-$D-}; done; ls out

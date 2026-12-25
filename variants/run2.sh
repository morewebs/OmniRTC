# Small camera layer variants. Shards 1,2: A; 3,4: B; 5,6: C. Odd = down, even = up.
D=down; ((SHARD%2==0)) && D=up
M=packages/client/src/connection/media.js
case $(((SHARD-1)/2)) in
  0) V=3; sed -i "/rid: 'l', scaleResolutionDownBy: 2,/s/L1T2/L1T3/" $M ;;
  1) V=4; sed -i "/rid: 'l', scaleResolutionDownBy: 2,/s/150_000/110_000/" $M ;;
  2) V=5; sed -i "/rid: 'l', scaleResolutionDownBy: 2,/{s/L1T2/L1T3/;s/150_000/120_000/}" $M ;;
esac
grep -n "rid: '" $M | head -2
SHARD=1 SHARDS=1 ROUNDS="1 2 3 4 5" timeout 2300 bash bench/arena/run.sh 1 --contestants omnirtc --directions $D --conditions clean,loss20,loss30,1mbit,300kbit,300kbit-loss10,step 2>&1 | grep -iE "error|fail|took|engine" | tail -20
mkdir -p out && for f in out/results-r*.jsonl; do mv $f ${f/results-/results-v$V-$D-}; done; ls out | wc -l

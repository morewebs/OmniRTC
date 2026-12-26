#!/bin/bash
# lv.sh "<arms>" <rounds> "<conditions for machine 1>:<directions>" ... : machine SHARD runs its own cells, arms alternating
ARMS=$1; ROUNDS=$2; shift 2; M=$SHARD; SPEC=${!M}; C=${SPEC%:*}; D=${SPEC#*:}; mkdir -p out/res
for r in $(seq $ROUNDS); do for a in $ARMS; do
  [ $SECONDS -gt 2250 ] && exit 0
  git checkout -q packages/client; node bench/arm.js $a
  extra=omnirtc; [ $r = 1 ] && [ $a = base ] && extra=omnirtc,mediasoup
  SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --contestants $extra --conditions $C --directions $D > out/res/$a-r$r.txt 2>&1 || echo "fail $a $r"
  for f in out/results-*.jsonl; do mv $f out/res/$a-$(basename $f); done
  grep -h adelay out/res/$a-r$r.txt | sed "s/^/$a /" | cut -c1-110
done; done

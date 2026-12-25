# base and candidate in the same run: round trips under loss, and 1 Mbit/s. Cells are shared over SHARDS machines.
C=$(for l in 10 20 30; do for r in 40 80 120 200; do printf 'loss%s-rtt%s,' $l $r; done; done)burst-rtt80,1mbit
SHARDS=6 ROUNDS="1 2 3 4 5 6 7 8" timeout 2350 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-base --conditions $C 2>&1 | grep -iE "error|fail|took|engine|selfcheck cpu" | tail -20
ls out

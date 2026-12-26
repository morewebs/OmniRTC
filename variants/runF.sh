# The loss cells again with the pick as committed (omnirtc), beside final (omnirtc-base).
C=$(for r in 40 80 120 200; do for l in 10 20 30; do printf 'loss%s-rtt%s,' $l $r; done; done)
SHARDS=4 ROUNDS="1 2 3 4 5" timeout 2700 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-base --directions down --conditions ${C%,} 2>&1 | grep -iE "error|fail|took|engine" | tail -20
ls out

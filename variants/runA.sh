# final (omnirtc-base) against final with the camera commits (omnirtc): round trips under loss, and narrow links.
C=$(for l in 10 20 30; do for r in 40 80 120 200; do printf 'loss%s-rtt%s,' $l $r; done; done)burst-rtt80,1mbit,600kbit,300kbit,300kbit-loss10,step
SHARDS=6 ROUNDS="1 2 3 4 5" timeout 2700 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-base --conditions $C 2>&1 | grep -iE "error|fail|took|engine|selfcheck cpu" | tail -20
ls out

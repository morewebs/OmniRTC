case $SHARD in 1) C=loss30,loss20;; 2) C=300kbit,300kbit-loss10,1mbit;; 3) C=step,jitter,duplex-loss10-1mbit;; esac
for r in 1 2 3; do SHARD=1 SHARDS=1 bash bench/arena/run.sh $r --contestants omnirtc --conditions $C --directions up; done

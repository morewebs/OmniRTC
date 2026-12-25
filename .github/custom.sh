for r in 1 2 3 4 5 6; do SHARDS=2 bash bench/arena/run.sh $r --conditions heal-300kbit,heal-80kbit,heal-1mbit-loss10 --contestants omnirtc; done

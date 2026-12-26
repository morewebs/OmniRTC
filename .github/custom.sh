for r in 1 2 3 4 5 6; do SHARDS=5 bash bench/arena/run.sh $r --conditions heal-300kbit,heal-1mbit,heal-dips,clean --contestants omnirtc; done

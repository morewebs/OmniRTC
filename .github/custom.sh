for r in 1 2 3; do SHARDS=2 bash bench/arena/run.sh $r --conditions heal-300kbit,heal-80kbit --contestants omnirtc; done

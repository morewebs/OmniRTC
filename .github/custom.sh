for r in 1 2 3 4 5 6; do SHARDS=3 bash bench/arena/run.sh $r --conditions heal-80kbit --contestants omnirtc; done

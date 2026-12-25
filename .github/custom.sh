R=$SHARD; C=500kbit; [ $((SHARD%2)) = 0 ] && C=700kbit
SHARD=1 SHARDS=1 bash bench/arena/run.sh $R --conditions $C --directions down --contestants omnirtc
sudo chown -R "$(id -u):$(id -g)" out

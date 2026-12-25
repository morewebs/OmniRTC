SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh 30 --conditions clean,loss30,step --directions down --contestants jitsi,omnirtc
sudo chown -R "$(id -u):$(id -g)" out

R=$((SHARD*100+2000))
SHARD=1 SHARDS=1 LANES=3 bash bench/arena/run.sh $R --conditions step --directions down --contestants omnirtc
for r in $(seq 1 7); do
  for lane in 0 1 2; do
    run=(node bench/arena/run.mjs --round $((R+r*3+lane)) --shard 1/1 --out out --conditions step --directions down --contestants omnirtc --lane $lane/3 --rooms skip)
    if ((lane > 0)); then run=(unshare --net --mount --propagation private sh -c 'mount -t tmpfs tmpfs /run/netns && mount -t sysfs sysfs /sys && ip link set lo up && exec "$@"' lane "${run[@]}"); fi
    sudo env "PATH=$PATH" "HOME=$HOME" ARENA_DEPS="$HOME/arena-deps" timeout -s KILL 600 "${run[@]}" > out/more-$lane.log 2>&1 &
  done
  wait
done
sudo chown -R "$(id -u):$(id -g)" out
# Keep the artefact small: whole logs of bad calls only.
node -e 'const fs=require("fs");for(const f of fs.readdirSync("out").filter(f=>f.startsWith("diag-"))){const d=JSON.parse(fs.readFileSync("out/"+f));const s=d.screen.filter(t=>t>=d.from-1000&&t<=d.to);let gap=0,at=0;for(let i=1;i<s.length;i++)if(s[i]-s[i-1]>gap){gap=s[i]-s[i-1];at=s[i-1]-d.from}console.log(f,"longest screen gap",gap.toFixed(0),"ms at",at.toFixed(0));}'

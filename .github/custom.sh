case $SHARD in 1) V="AFTER=0";; 2) V="AFTER=5";; 3) V="AFTER=10";; 4) V="AFTER=20";; 5) V="AFTER=60";; esac
export SCORE=1mbit,bufferbloat,300kbit,300kbit-loss10,far-1mbit,mobile,clean,stalls,rate-steps,dips SEEDS=80
echo "arm $V"; env $V cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep "^CSV,down\|^error" -A3 | grep -v "CSV,up"

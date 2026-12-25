case $SHARD in 1) V="CUT=0";; 2) V="CUT=1";; 3) V="CUT=1 TIMES=1.5 PLUS=300000";; 4) V="CUT=1 TIMES=1.2 PLUS=300000";; esac
export SCORE=1mbit,bufferbloat,300kbit,300kbit-loss10,far-1mbit,mobile,clean,loss20,rate-steps,dips SEEDS=80
echo "arm $V"; env $V cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep "^CSV,down\|^error" -A3 | grep -v "CSV,up"

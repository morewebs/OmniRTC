case $SHARD in 1) V="BACK=0.85";; 2) V="BACK=0.85 CEIL=1";; 3) V="BACK=0.7";; 4) V="BACK=0.85 RATIO=1.5";; 5) V="BACK=0.7 CEIL=1 RATIO=3";; esac
export SCORE=1mbit,bufferbloat,300kbit,300kbit-loss10,far-1mbit,mobile,clean,stalls,rate-steps,dips SEEDS=80
echo "arm $V"; env $V cargo test --release -q -p omnirtc-core --lib bwe 2>&1 | grep -E "^error|FAILED|test result|^seed|panicked" -A6
env $V cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep "^CSV,down\|^error" -A3 | grep -v "CSV,up"

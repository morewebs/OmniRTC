case $SHARD in 1) V="QUICK=0";; 2) V="QUICK=700";; 3) V="QUICK=700 EXPIRE=1";; 4) V="QUICK=1500 EXPIRE=1";; 5) V="QUICK=1500";; esac
echo "arm $V"; cargo test --release -q -p omnirtc-sfu --lib --no-run 2>&1 | grep "^error" -A9
printf '%s\n' clean cut600 loss5 loss10 loss15 loss20 loss30 burst 1000k 1000k+l10 300k 300k+l10 | xargs -P4 -I{} env $V SEEDS=60 SCORE={} cargo test --release -q -p omnirtc-sfu --lib upload_scorecard -- --ignored --nocapture 2>&1 | grep "^UP,Cam"

case $SHARD in 1) V="BELOW=0";; 2) V="BELOW=360000";; 3) V="BELOW=800000";; 4) V="BELOW=800000 MEASURE=1000";; esac
env $V cargo test --release -p omnirtc-sfu --lib knobs -- --nocapture 2>&1 | grep -E "^KNOB|^error" -A3 | sed "s/^/[$V] /"

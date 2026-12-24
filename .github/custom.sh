F=crates/omnirtc-core/src/bwe.rs
if [ $SHARD -ge 3 ]; then sed -i "s/} else if queued - self.latest_queue_ms > QUEUE_LOW_MS\$/} else if queued > QUEUE_HIGH_MS \&\& queued - self.latest_queue_ms > QUEUE_LOW_MS/" $F; echo "RULE a65be27"; else echo "RULE new"; fi; git diff --stat
SCORE=rate-steps,loss20,mobile SEEDS=200 cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep "^side\|^down\|^error"

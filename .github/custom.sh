cargo test --release -q -p omnirtc-sfu --lib voice_does_not_wait 2>&1 | grep -E "panicked|test result|p95_ms" | head

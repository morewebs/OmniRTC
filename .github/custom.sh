cargo test --release -p omnirtc-sfu --lib traced_down -- --nocapture 2>&1 | grep -E "^error|^RUN|TR |panicked" -A3 | cut -c1-500

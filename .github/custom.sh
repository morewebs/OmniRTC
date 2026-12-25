cargo test --release -p omnirtc-sfu --lib traced_down -- --nocapture 2>&1 | grep "^TR\|^error" -A3 > out/trace.txt

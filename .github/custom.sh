T=proving::a_camera_keeps_moving_on_a_link_too_slow_for_the_screen
if [ $SHARD = 1 ]; then cargo test --release --workspace --no-fail-fast 2>&1 | grep -E "^error|FAILED|panicked|test result" -A1 | cut -c1-600 | tail -60; exit 0; fi
cargo test --release -p omnirtc-sfu --lib --no-run >/dev/null 2>&1
for i in $(seq 50); do cargo test --release -p omnirtc-sfu --lib -- --exact $T 2>&1 | grep -E "^test proving|panicked" -A1 | grep -vE "^--|note:" | cut -c1-700; done > r.txt
grep "^test proving" r.txt | sort | uniq -c; echo "--- why"; grep -A1 panicked r.txt | grep -v "^--" | cut -c1-700

case $SHARD in
1) cargo fmt --all --check; echo "fmt $?"; cargo clippy --workspace --all-targets -- -D warnings 2>&1 | grep -vE 'Checking|Compiling|Download' | tail -60; echo clippy done;;
2) cargo test --release -p omnirtc-core 2>&1 | grep -E "^error|FAILED|panicked|test result|-->" -A6 | tail -60;;
3) cargo test --release -p omnirtc-sfu --lib -- --skip proving 2>&1 | grep -E "^error|FAILED|panicked|test result|-->" -A6 | tail -80;;
*) cargo test --release -p omnirtc-sfu --lib --no-run >/dev/null 2>&1
 T=$(cargo test --release -p omnirtc-sfu --lib proving -- --list 2>/dev/null | sed -n 's/: test$//p' | awk -v s=$((SHARD-4)) 'NR%8==s')
 cargo test --release -p omnirtc-sfu --lib -- --exact $T 2>&1 | grep -E "^error|FAILED|panicked|test result" -A4 | cut -c1-500 | tail -60;;
esac

mkdir -p out
B=crates/omnirtc-core/src/bwe.rs
short() { sed -i 's/^const PROBE_FOR_US: i64 = 250_000;/const PROBE_FOR_US: i64 = 180_000;/' $B; }
waits() { sed -i "s/^const PROBE_WAIT: \[Duration; 2\] = .*/const PROBE_WAIT: [Duration; 2] = [Duration::from_secs($1), Duration::from_secs($2)];/" $B; }
case $SHARD in
2) short;;
3) waits 4 40;;
4) short; waits 4 32;;
5) short; waits 4 32; sed -i 's/^const PROBE_TIMES: f64 = 1.25;/const PROBE_TIMES: f64 = 1.2;/' $B;;
esac
cargo test --release -p omnirtc-sfu --lib zz_train -- --ignored --nocapture --test-threads=1 > out/w.txt 2>&1
for t in flicker heals healthy_or_narrow narrow_lossy stays_narrow; do cargo test --release -p omnirtc-sfu --lib $t -- --nocapture > out/t-$t.txt 2>&1; echo "$t $(grep -h 'test result: [a-zA-Z]*\. [0-9]* passed; [0-9]* failed' out/t-$t.txt | head -1 | cut -d';' -f1-2)"; grep -h '^flicker\|^[0-9.]* [0-9]*$' out/t-$t.txt | cut -c1-90; done
grep -c '^[LSP] ' out/w.txt; grep -a '^error' -A10 out/w.txt | head -30

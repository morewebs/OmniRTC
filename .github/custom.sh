mkdir -p out
export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true DIAG=1
B=crates/omnirtc-core/src/bwe.rs
past() { sed -i "s/^const PAST_CEILING: f64 = 1.1;/const PAST_CEILING: f64 = $1;/; s/^const PAST_PER_SECOND: f64 = 1.01;/const PAST_PER_SECOND: f64 = $2;/" $B; }
waits() { sed -i "s/^const PROBE_WAIT: \[Duration; 2\] = .*/const PROBE_WAIT: [Duration; 2] = [Duration::from_secs($1), Duration::from_secs($2)];/" $B; }
forf() { sed -i "s/^const PROBE_FOR_US: i64 = 180_000;/const PROBE_FOR_US: i64 = $1;/" $B; }
sed -i 's/^const FOOLED_WAIT: Duration = .*/const FOOLED_WAIT: Duration = Duration::from_secs(12);/' $B
case $SHARD in
1) past 1.0 1.01; waits 4 5;;
2) past 1.1 1.01; waits 4 5;;
3) past 1.0 1.01; waits 3 5; forf 250_000;;
4) past 1.1 1.01; waits 3 5; forf 250_000;;
5) past 1.0 1.01; waits 4 8;;
6) past 9.0 1.01; waits 4 5;;
esac
cargo test --release -q -p omnirtc-sfu --lib zz_bb -- --ignored --nocapture --test-threads=1 > out/bb.txt 2>&1
grep '^R ' out/bb.txt | awk '{n++; p+=$4; if($4>190)h++; if($6>=1000)s++} END{print "bb n",n,"p95",p/n,"over190",h+0,"sil",s+0}'
grep '^R ' out/bb.txt | grep -o 'Some((.*' | tr -d 'Some()' | awk -F, '{f+=$1; z+=$2; n++; if($1<6)l++} END{print "screen fps",f/n,"frozen",z/n,"below6",l}'
cargo test --release -p omnirtc-sfu --lib -- --nocapture > out/a.txt 2>&1
grep -h '^test result\|^    proving\|^    [a-z_]*::' out/a.txt; grep -h '^300000 [123] \|^150000 [123] ' out/a.txt | tr '\n' ' '; echo
grep -h -A1 'mod.rs:676' out/a.txt | tail -1; grep -h '^300kbit: ' out/a.txt | grep -o 'probe_pct: [0-9.]*'; grep -h -A1 'panicked' out/a.txt | grep -o 'screen: Some(Video { fps: [0-9.]*, high_pct: [0-9.]*, frozen_pct: [0-9.]*' | head -3

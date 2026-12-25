mkdir -p out
B=crates/omnirtc-core/src/bwe.rs
sed -i 's/^        if self.trains.len() < TRAINS_OLD + TRAINS_NEW$/        if true {\n            return;\n        }\n&/; s/^        worth.then(.*$/        let _ = worth;\n        None/' $B
[ $SHARD = 2 ] && sed -i 's/^    pub fn healed(&mut self, want: u64, held: bool, now: Instant) -> bool {$/&\n        let _ = (want, held, now);\n        if true {\n            return false;\n        }/' $B
sed -i 's/^    assert!(heard > 97.0 \&\& p95 < 450, "{heard} {p95}");$/    println!("F {heard} {p95}");\n&/' crates/omnirtc-sfu/src/proving/mod.rs
for i in 1 2 3 4 5; do cargo test --release -p omnirtc-sfu --lib a_flickering -- --nocapture 2>&1 | grep -a '^F \|F [0-9]' ; done > out/w.txt; cat out/w.txt

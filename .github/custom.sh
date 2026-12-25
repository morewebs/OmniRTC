mkdir -p out
[ $SHARD = 2 ] && sed -i 's/^        if self.trains.len() < TRAINS_OLD + TRAINS_NEW$/        if true {\n            return;\n        }\n&/; s/^        worth.then(.*$/        let _ = worth;\n        None/' crates/omnirtc-core/src/bwe.rs
cargo test --release -p omnirtc-sfu --lib zz_mobile -- --ignored --nocapture --test-threads=1 > out/w.txt 2>&1
grep -c '^M ' out/w.txt; grep -a '^error' -A10 out/w.txt | head -30

T=(1_200_000 800_000 500_000 300_000); N=(1mbit-loss30 300kbit-loss30 mobile)
i=$((SHARD-1)); t=${T[$((i%4))]}; export DIAG=${N[$((i/4))]}
git apply stages/9.patch; cat stages/diag.rs >> crates/omnirtc-sfu/src/proving/mod.rs
sed -i "s/^const EMERGENCY_PARITY_FROM: u64 = .*/const EMERGENCY_PARITY_FROM: u64 = $t;/" crates/omnirtc-sfu/src/room.rs; grep -n "^const EMERGENCY_PARITY_FROM" crates/omnirtc-sfu/src/room.rs
cargo test --release -p omnirtc-sfu --lib diag_measure -- --nocapture 2>&1 | grep -E 'DIAG|error|test result|panicked' | sed "s/^/T$t /"

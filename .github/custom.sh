cargo build -q -p omnirtc-sfu 2>&1 | grep -A14 "^error" | head -50
cargo fmt --all -- --check && echo "fmt ok"
cargo clippy -q --workspace --all-targets -- -D warnings >clippy.txt 2>&1 && echo "clippy ok" || tail -30 clippy.txt
export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
cargo test --release -q --workspace 2>&1 | grep -aE "^---- |panicked|assert|left:|right:|test result" | head -60

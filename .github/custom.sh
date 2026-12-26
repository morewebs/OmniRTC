cargo fmt --all -- --check && echo "fmt ok"
cargo clippy -q --workspace --all-targets -- -D warnings >clippy.txt 2>&1 && echo "clippy ok" || tail -30 clippy.txt
export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
cargo test --release -q --workspace --no-fail-fast 2>&1 | grep -aE "^---- |panicked|assert|left:|right:|test result" | head -60
for t in at_20_percent_loss_parity a_bad_upload_is_asked; do
  f=0; for i in $(seq 30); do cargo test --release -q -p omnirtc-sfu $t >o.txt 2>&1 || f=$((f+1)); done
  echo "$t failed $f of 30"
done

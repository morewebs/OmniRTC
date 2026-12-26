export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
cargo test --release -q -p omnirtc-sfu --no-run 2>&1 | grep -A10 "^error"
for t in at_20_percent_loss_parity a_bad_upload_is_asked; do
  f=0; for i in $(seq 60); do cargo test --release -q -p omnirtc-sfu $t >o.txt 2>&1 || { f=$((f+1)); grep -a -A2 "panicked" o.txt | sed -n 2,3p | cut -c1-200 >>why.txt; }; done
  echo "$t failed $f of 60"; head -6 why.txt; rm -f why.txt
done

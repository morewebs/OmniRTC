export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
for i in 1 2 3; do echo "s$SHARD run $i: $(cargo test --release -q -p omnirtc-sfu --lib 2>&1 | grep -oE "^thread .[^ ]+.|test result: [A-Za-z]+. [0-9]+ passed; [0-9]+ failed|^error.*" | tr "\n" " ")"; done

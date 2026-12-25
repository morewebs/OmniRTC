for i in $(seq 1 12); do cargo test --release -q -p omnirtc-sfu --lib proving::a_long_pause 2>&1 | grep -aE "^\[|test result" | tr '\n' ' '; echo; done

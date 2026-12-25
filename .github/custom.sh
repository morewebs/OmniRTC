case $SHARD in
1) cargo fmt --all --check; echo "fmt $?"; cargo clippy --workspace --all-targets -- -D warnings 2>&1 | grep -vE 'Checking|Compiling|Download' | tail -40; echo clippy done;;
2) cargo test --release --workspace --no-fail-fast 2>&1 | grep -E "^error|FAILED|panicked|test result|Running" -A1 | cut -c1-600 | tail -80;;
3) cargo test --release -p omnirtc-sfu --lib --no-run >/dev/null 2>&1; F=0
 for i in $(seq 40); do O=$(cargo test --release -q -p omnirtc-sfu --lib -- --exact proving::a_bad_upload_is_asked_for_sparingly_and_the_picture_still_moves 2>&1) || { F=$((F+1)); echo "$O" | grep -oE "mod.rs:[0-9]+|screen: Some.*frozen_pct: [0-9.]+" | cut -c1-260; }; done; echo "a_bad_upload: $F of 40 fail";;
4) cargo test --release -p omnirtc-sfu --lib --no-run >/dev/null 2>&1; F=0
 for i in $(seq 40); do O=$(cargo test --release -q -p omnirtc-sfu --lib -- --exact proving::a_voice_on_a_narrow_link_that_fades_is_all_but_whole 2>&1) || { F=$((F+1)); echo "$O" | grep -oE "\[[0-9., ]+\]"; }; done; echo "a_voice_fades: $F of 40 fail";;
esac

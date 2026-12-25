cargo test --release -q -p omnirtc-sfu --lib --no-run 2>&1 | tail -1
for t in proving::a_screen_keyframe_gets_through tests::copies_of_voice_that_repairs; do
  echo "$t:"; for i in $(seq 1 150); do cargo test --release -q -p omnirtc-sfu --lib $t 2>&1 | grep -aq "test result: ok. 1 passed" && printf P || printf F; done; echo
done

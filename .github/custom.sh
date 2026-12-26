cargo fmt --all -- --check >/dev/null && echo "fmt ok" || echo "FMT FAILS"
cargo clippy -q --workspace --all-targets -- -D warnings >clippy.txt 2>&1 && echo "clippy ok" || { echo "CLIPPY FAILS"; tail -20 clippy.txt; }
export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
git fetch -q --depth 1 https://github.com/morewebs/OmniRTC ci/av1-reqbase && git worktree add -q --detach "$RUNNER_TEMP/base" FETCH_HEAD || { echo "no base"; exit 1; }
MINE=$PWD
run() { (cd "$1" && cargo test --release -q -p omnirtc-sfu --lib proving::emergency_repair_keeps_a_narrow 2>&1); }
run "$MINE" >/dev/null; run "$RUNNER_TEMP/base" >/dev/null
m= b=
for i in $(seq 1 100); do
  run "$MINE" | grep -aq "test result: ok. 1 passed" && m+=P || m+=F
  run "$RUNNER_TEMP/base" | grep -aq "test result: ok. 1 passed" && b+=P || b+=F
done
echo "mine $m"; echo "base $b"; echo "failures: mine $(printf %s "$m" | tr -cd F | wc -c), base $(printf %s "$b" | tr -cd F | wc -c)"

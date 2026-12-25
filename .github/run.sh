# Runs one named job; $1 is the job. Files put in out/ are kept.
case "$1" in
  rust) R=0
    cargo fmt --all -- --check || R=1
    cargo clippy -q --workspace --all-targets -- -D warnings || R=1
    # Optimised, with the checks of a debug build: the proving ground takes seconds instead of minutes.
    export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
    cargo test --release -q --workspace || R=1
    exit $R ;;
  client) cd packages/client && node --test && { [ ! -f scorecard/voice.js ] || SEEDS=${SEEDS:-20} node scorecard/voice.js; } ;;
  score-*) # every sixth network profile, so six machines cover them all
    export SCORE=$(sed '/^mod tests/,$d' crates/omnirtc-sim/src/profiles.rs | grep -oE '"[a-z0-9-]+"' | tr -d '"' | sort -u | awk -v k=${1#score-} 'NR%6==k%6' | paste -sd,)
    echo "profiles: $SCORE"; [ -n "$SCORE" ] || { echo "no profile names found"; exit 1; }; SEEDS=${SEEDS:-40} cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture ;;
  shard-*) export SHARD=${1#shard-}; bash .github/custom.sh ;;
esac

# Runs one named job; $1 is the job. Files put in out/ are kept.
case "$1" in
  rust) R=0
    cargo fmt --all -- --check || R=1
    cargo clippy -q --workspace --all-targets -- -D warnings || R=1
    cargo test -q --workspace || R=1
    exit $R ;;
  client) cd packages/client && node --test && { [ ! -f scorecard/voice.js ] || SEEDS=${SEEDS:-20} node scorecard/voice.js; } ;;
  score-*) # every sixth network profile, so six machines cover them all
    export SCORE=$(grep -ohE 'name: "[a-z0-9-]+"' crates/omnirtc-sim/src/profiles.rs | cut -d'"' -f2 | awk -v k=${1#score-} 'NR%6==k%6' | paste -sd,)
    echo "profiles: $SCORE"; SEEDS=${SEEDS:-40} cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture ;;
  shard-*) export SHARD=${1#shard-}; bash .github/custom.sh ;;
esac

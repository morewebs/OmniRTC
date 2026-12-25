P=crates/omnirtc-sim/src/profiles.rs
if [ $SHARD -le 2 ]; then
  NAME=now; [ $SHARD = 2 ] && { NAME=voice-own; node voiceown.mjs || exit 1; }
  export SCORE=loss50,loss30,loss20,300kbit-loss10,300kbit-loss30,1mbit-loss10,1mbit-loss30,burst,mobile
else
  K=$(( (SHARD-3)/2 )); OFF=$(( K*37000 )); NAME=dtls; [ $(( SHARD%2 )) = 0 ] && { NAME=no-dtls; sed -i '/set_crypto_provider/d' crates/omnirtc-sfu/src/peer.rs; }
  sed -i "s/(i \* 10 \* SECOND, Action::Set(narrow(250_000)))/(i * 10 * SECOND + $OFF, Action::Set(narrow(250_000)))/; s/((i \* 10 + 1) \* SECOND, Action::Set(narrow(4_000_000)))/((i * 10 + 1) * SECOND + $OFF, Action::Set(narrow(4_000_000)))/" $P
  NAME=$NAME+$((OFF/1000)); export SCORE=dips
fi
git diff --stat | tail -1
export SEEDS=40; cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep -E "^CSV,down|^error" | sed "s/^/$NAME /"

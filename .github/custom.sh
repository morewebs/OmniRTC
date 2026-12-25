# The scorecard's listener is str0m, which asks again every 33 ms and gives a packet up after 5 requests. Here it asks
# about once a round trip, up to 10 times, as libwebrtc's nack_requester does. A scratch patch, for this measurement only.
cargo fetch -q
S=$(ls -d ~/.cargo/registry/src/*/str0m-0.16.2); rm -rf /tmp/str0m; cp -r "$S" /tmp/str0m
sed -i 's/^const NACK_MIN_INTERVAL: Duration = Duration::from_millis(33);/const NACK_MIN_INTERVAL: Duration = Duration::from_millis(90);/' /tmp/str0m/src/session.rs
sed -i 's/^const MAX_NACKS: u8 = 5;/const MAX_NACKS: u8 = 10;/' /tmp/str0m/src/streams/register_nack.rs
grep -h "const NACK_MIN_INTERVAL\|const MAX_NACKS" /tmp/str0m/src/session.rs /tmp/str0m/src/streams/register_nack.rs
printf '\n[patch.crates-io]\nstr0m = { path = "/tmp/str0m" }\n' >> Cargo.toml
SCORE=loss10,loss20,loss30,far-loss20,burst,300kbit-loss10,1mbit-loss10,mobile SEEDS=40 cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep -E "^CSV,|^error|panicked"

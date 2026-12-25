R=crates/omnirtc-sfu/src/room.rs
python3 - <<'P'
p='crates/omnirtc-sfu/src/room.rs'
s=open(p,newline='').read()
a=s.index('            (estimate * 9 / 10)'); b=s.index('.max(peer.camera_bps)',a)+len('.max(peer.camera_bps)')
s=s[:a]+'''            let voice = peer.voice_wire_bps;
            let less = (estimate * 9 / 10).saturating_sub(voice);
            match std::env::var("EXP").as_deref().unwrap_or("") {
                "full" => estimate.saturating_sub(voice),
                "narrow" if estimate >= 360_000 => estimate * 9 / 10,
                "half" => less.max(estimate / 2),
                "old" => estimate * 9 / 10,
                "mid" => (estimate * 19 / 20).saturating_sub(voice),
                _ => less,
            }
            .max(peer.camera_bps)'''+s[b:]
open(p,'w',newline='').write(s)
P
case $SHARD in 1) E=fix ;; 2) E=full ;; 3) E=narrow ;; 4) E=half ;; 5) E=old ;; 6) E=mid ;; esac
run() { EXP=$E SCORE=$1 SEEDS=40 cargo test --release -q -p omnirtc-sfu scorecard -- --ignored --nocapture 2>&1 | grep -E "CSV,down|^error|^ +-->" | sed "s/^/$E screen=$2 /"; }
run 300kbit,300kbit-loss10,dips,1mbit plain
SCREEN=text run 300kbit,300kbit-loss10 text
RATE_KBPS=500 run 300kbit at500
RATE_KBPS=500 SCREEN=text run 300kbit at500text
EXP=$E cargo test --release -q -p omnirtc-sfu --lib -- screen_keyframe voice_does_not camera_keeps 2>&1 | grep -E "panicked|test result|^[0-9]" -A1 | sed "s/^/$E /" | cut -c1-250

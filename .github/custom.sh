python3 - <<'P'
p='crates/omnirtc-sfu/src/proving/mod.rs'
s=open(p).read()
a=s.index('fn voice_does_not_wait_behind_video_on_a_narrow_link')
a=s.rindex('#[test]',0,a)
s=s[:a]+'''#[test]
fn probe_voice() {
    for secs in [30, 60] {
        let (mut w, mut f) = (vec![], vec![]);
        for seed in 1..=16 {
            let score = run(&named("300kbit", secs), Side::Listener, seed);
            w.push(score.p95_ms);
            f.push(score.camera.unwrap().frozen_pct as u64);
        }
        eprintln!("PROBE {secs} {w:?} {f:?}");
    }
    let score = seeds("300kbit", |_| {}, Options::default());
    eprintln!("PROBE seeds {} {:?}", score.p95_ms, score.camera);
}

'''+s[a:]
open(p,'w').write(s)
P
cargo test --release -q -p omnirtc-sfu --lib probe_voice -- --nocapture 2>&1 | grep PROBE

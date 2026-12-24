
#[test]
fn diag_measure() {
    let name = std::env::var("DIAG").unwrap();
    std::thread::scope(|scope| {
        for worker in 0..4u64 {
            let name = name.clone();
            scope.spawn(move || {
                for turn in 0..10u64 {
                    let seed = 1 + (worker * 10 + turn) % 8;
                    if name == "outage3" {
                        let s = run(&named("outage3", 30), Side::Listener, seed);
                        println!("DIAG outage3 {seed} {:.1}", s.camera.unwrap().high_pct);
                    } else {
                        let on = run_with(&named(&name, 20), Side::Listener, seed, EMERGENCY_ON);
                        let off = run(&named(&name, 20), Side::Listener, seed);
                        for (k, s) in [("on", on), ("off", off)] {
                            println!(
                                "DIAG {name} {seed} {k} heard {:.1} parity {:.1} cam_frozen {:.1} screen_frozen {:.1} est {:.0}",
                                s.heard_pct, s.parity_pct, s.camera.unwrap().frozen_pct,
                                s.screen.unwrap().frozen_pct, s.estimate_kbps.unwrap_or(0.0)
                            );
                        }
                    }
                }
            });
        }
    });
}

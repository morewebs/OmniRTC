import fs from 'fs';
const ed=(f,ps)=>{let s=fs.readFileSync(f,'utf8');for(const[a,b]of ps){if(s.split(a).length!==2)throw new Error(f+' not once: '+a.slice(0,70));s=s.replace(a,()=>b)}fs.writeFileSync(f,s)};
ed('crates/omnirtc-core/src/repair.rs',[
['    Keyframe,\n    /// The base temporal layer','    Keyframe,\n    /// A change to the shared screen. A still one changes by a hundred bytes at a time, and the\n    /// picture stands from the first that is missing until a keyframe has crossed.\n    Screen,\n    /// The base temporal layer'],
['    video_repair: usize,\n    parity: usize,\n}','    video_repair: usize,\n    /// The part of it that went to changes of the shared screen.\n    screen_repair: usize,\n    parity: usize,\n}'],
['                Priority::Base => Some(video),','                Priority::Screen | Priority::Base => Some(video),'],
['        if !(within && fits) {',`        // A link that has just narrowed is full of what was sent before, and camera resends take the
        // fifth that repair may still have. A twentieth is the shared screen's own.
        let own = priority == Priority::Screen
            && purpose == Purpose::Resend
            && self.link_bps.is_some_and(|bps| {
                let window = BUCKET.as_millis() as u64 * BUCKETS as u64;
                (sum.screen_repair + bytes) as u64 <= bps * window / 8_000 / 20
            });
        if !(within && fits || own) {`],
['            bucket.video_repair += bytes;\n        }','            bucket.video_repair += bytes;\n            if priority == Priority::Screen {\n                bucket.screen_repair += bytes;\n            }\n        }'],
['            video_repair: a.video_repair + b.video_repair,\n','            video_repair: a.video_repair + b.video_repair,\n            screen_repair: a.screen_repair + b.screen_repair,\n'],
['    #[test]\n    fn a_resend_goes_once_a_round_trip',`    #[test]
    fn a_change_of_the_screen_is_made_good_on_a_link_that_has_just_narrowed() {
        let now = Instant::now();
        let mut budget = RepairBudget::default();
        budget.media(false, 600_000, now);
        budget.set_link(300_000);
        while budget.ask(Purpose::Resend, Priority::Base, 1_000, now) {}
        let changes = (0..100)
            .filter(|_| budget.ask(Purpose::Resend, Priority::Screen, 125, now))
            .count();
        // A twentieth of the 75 kB that the link carries in the window.
        assert_eq!(changes, 30);
        assert!(!budget.ask(Purpose::Resend, Priority::Base, 125, now));
    }

    #[test]
    fn a_resend_goes_once_a_round_trip`]]);
ed('crates/omnirtc-sfu/src/room.rs',[
['                    (false, 0) => Repair::Base,','                    (false, 0) if kind == TrackKind::Screen => Repair::Screen,\n                    (false, 0) => Repair::Base,']]);

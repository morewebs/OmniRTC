import fs from 'fs';const mode=process.argv[2];
const ed=(f,ps)=>{let s=fs.readFileSync(f,'utf8');for(const[a,b]of ps){if(s.split(a).length!==2)throw new Error(f+' not once: '+a.slice(0,60));s=s.replace(a,()=>b)}fs.writeFileSync(f,s)};
const cond=[];
if(mode.includes('flow'))cond.push('peer.bwe.flowing()');
if(mode.includes('cap'))cond.push('in_turn');
const head=mode.includes('cap')?`        // In turns with the cameras, so that keyframe after keyframe cannot hold them for good.
        let crossing = peer
            .pacer
            .any(0, |packet| packet.priority == Repair::Keyframe);
        let turn = peer.crossing.filter(|at| now.saturating_duration_since(*at) < HOLD_FOR * 2);
        peer.crossing = match (turn, crossing) {
            (Some(at), _) => Some(at),
            (None, true) => Some(now),
            (None, false) => None,
        };
        let in_turn = peer
            .crossing
            .is_some_and(|at| now.saturating_duration_since(at) < HOLD_FOR);
`:'';
ed('crates/omnirtc-sfu/src/room.rs',[
[`        let keep = match estimate < VOICE_ROOM_BELOW
            && peer.lossy.is_some()
`,`${head}        let keep = match estimate < VOICE_ROOM_BELOW
            && peer.lossy.is_some()
${cond.map(c=>`            && ${c}\n`).join('')}`]]);
if(mode.includes('cap')){
 let f='crates/omnirtc-sfu/src/room.rs',s=fs.readFileSync(f,'utf8');const m=s.match(/^const VOICE_ROOM_BELOW.*$/m);if(!m)throw 'no const';
 s=s.replace(m[0],()=>m[0]+'\n/// The cameras wait at most this long for a screen keyframe, and then have as long to themselves.\nconst HOLD_FOR: Duration = Duration::from_millis('+(process.argv[3]||1500)+');');fs.writeFileSync(f,s);
 ed('crates/omnirtc-sfu/src/peer.rs',[['    pub crowded_out: Option<Instant>,\n','    pub crowded_out: Option<Instant>,\n    /// When a screen keyframe last began to hold the cameras back.\n    pub crossing: Option<Instant>,\n'],['            crowded_out: None,\n','            crowded_out: None,\n            crossing: None,\n']]);
}

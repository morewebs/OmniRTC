import fs from 'fs';const f='crates/omnirtc-core/src/repair.rs';let s=fs.readFileSync(f,'utf8');
const r=(a,b)=>{if(s.split(a).length!==2)throw new Error('not once: '+a.slice(0,60));s=s.replace(a,()=>b)};
r(`        // Video leaves part of that free, so that voice copies find room when they come.
`,`        // Video leaves part of that free, so that voice copies find room when they come, and
        // what video's repair has taken never counts against the fifth for voice.
`);
r(`            (all + sum.parity) as u64 + kept <= room.max(link / 5)
`,`            let own = priority == Priority::Voice && purpose != Purpose::Parity;
            (all + sum.parity) as u64 + kept <= room.max(link / 5)
                || (own && (sum.voice_repair + bytes) as u64 <= link / 5)
`);fs.writeFileSync(f,s);

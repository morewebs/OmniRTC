cat > /tmp/trace.js <<'JSEND'
// Temporary logging for one CI run; never committed.
const fs = require('fs');
function ins(f, anchor, add, where = 'after') {
  const s = fs.readFileSync(f, 'utf8');
  const i = s.indexOf(anchor);
  if (i < 0) throw new Error('no anchor ' + anchor);
  const at = where === 'after' ? i + anchor.length : i;
  fs.writeFileSync(f, s.slice(0, at) + add + s.slice(at));
}
const room = 'crates/omnirtc-sfu/src/room.rs';
ins(room, '            // With no voice and every picture paused nothing is sent at all',
`            if !sources.is_empty() {
                tracing::info!("D alloc est={} proven={} budget={budget} spare={spare} flowing={} lossy={} q0={} q1={} picks={:?} opts={:?} cur={:?}",
                    listener.bwe.estimate_bps(), listener.bwe.proven_bps(), listener.bwe.flowing(), listener.lossy.is_some(),
                    listener.pacer.queued(0), listener.pacer.queued(1),
                    picks.iter().map(|p| (p.0 .2, p.1.map(|l| (l.spatial, l.temporal)))).collect::<Vec<_>>(),
                    sources.iter().map(|s| (s.key.2, s.options.iter().map(|o| (o.0.spatial, o.0.temporal, o.1)).collect::<Vec<_>>())).collect::<Vec<_>>(),
                    sources.iter().map(|s| (s.key.2, listener.subscriptions[&s.key].forward.current())).collect::<Vec<_>>());
            }
`, 'before');
ins(room, 'let ready = peer.pacer.drain(rate, keep, now);\n',
`        {
            let (mut k0, mut k1) = (0, 0);
            for p in &ready {
                if p.priority == Repair::Keyframe {
                    if peer.subscriptions.get(&p.source).is_some_and(|s| s.kind == TrackKind::Screen) { k0 += p.payload.len() } else { k1 += p.payload.len() }
                }
            }
            if k0 + k1 > 0 {
                tracing::info!("D sent screenkf={k0} camkf={k1} rate={rate} keep={keep} q0={} q1={}", peer.pacer.queued(0), peer.pacer.queued(1));
            }
        }
`);
ins(room, '            if old {\n', `                tracing::info!("D stale class={class} waited={waited:?} bytes={}", peer.pacer.queued(class));\n`);
ins(room, 'publisher.keyframe_came.insert((source.2, layer), now);\n',
`            tracing::info!("D kf_in mid={:?} layer={layer} {kind:?} bytes={}", source.2, recent.iter().filter(|r| r.timestamp == arrived.timestamp).map(|r| r.payload.len()).sum::<usize>());
`);
ins(room, 'if listener.seen.insert((kind, "out")) {\n', `                tracing::info!("D first_out {kind:?}");\n`);
ins('crates/omnirtc-sfu/src/peer.rs', 'stream.request_keyframe(KeyframeRequestKind::Pli);\n', `            tracing::info!("D pli mid={mid:?} rank={rank}");\n`);
JSEND
node /tmp/trace.js || exit 1
for r in 1 2 3; do SHARD=1 SHARDS=1 LANES=1 bash bench/arena/run.sh $r --contestants omnirtc --conditions 300kbit,300kbit-loss10 --directions down 2>&1 | grep -E "^---|heard|joined|error" ; mkdir -p out/r$r; cp out/*server-l0.log out/*.jsonl out/r$r/ 2>/dev/null; grep -E "join" out/*.jsonl | grep -oE '"(condition|join_screen_s|join_video_s|join_audio_s)":[^,]+' | paste -sd' '; done

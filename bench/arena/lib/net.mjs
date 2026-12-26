// Two clients, each behind a router, all in network namespaces; the server is in the root one.
//   server (10.99.0.1) -- 10.N.1.0/30 -- router N -- 10.N.2.0/30 -- client N
// Delay and loss are netem on the sender's side of a direction; the rate limit and its queue are
// on the router's next hop, so the two never share a queue.
import { execFileSync } from 'node:child_process';

export const SERVER_IP = '10.99.0.1';
export const PARTIES = { speaker: 1, listener: 2 };

const sh = (cmd) => execFileSync('sh', ['-c', cmd], { encoding: 'utf8' });
const inNs = (ns, cmd) => sh(`ip netns exec ${ns} sh -c '${cmd}'`);
// Without this, segmented super-packets pass netem as one and are lost or kept as one.
const NO_OFFLOAD = (dev) => `ethtool -K ${dev} gso off gro off tso off tx-udp-segmentation off >/dev/null 2>&1 || true; ip link set ${dev} gso_max_segs 1`;

export function teardown() {
  for (const n of Object.values(PARTIES)) {
    sh(`ip netns del cl${n} 2>/dev/null; ip netns del rt${n} 2>/dev/null; ip link del r${n} 2>/dev/null; true`);
  }
  sh('ip link del arena0 2>/dev/null; true');
}

export function setup() {
  teardown();
  sh(`ip link add arena0 type dummy && ip addr add ${SERVER_IP}/32 dev arena0 && ip link set arena0 up`);
  for (const n of Object.values(PARTIES)) {
    const [rt, cl] = [`rt${n}`, `cl${n}`];
    sh(`ip netns add ${rt} && ip netns add ${cl}`);
    sh(`ip link add r${n} type veth peer name up0 netns ${rt}`);
    sh(`ip -n ${rt} link add down0 type veth peer name eth0 netns ${cl}`);
    sh(`ip addr add 10.${n}.1.1/30 dev r${n} && ip link set r${n} up && ${NO_OFFLOAD(`r${n}`)}`);
    inNs(rt, `ip link set lo up; ip addr add 10.${n}.1.2/30 dev up0; ip link set up0 up; ip addr add 10.${n}.2.1/30 dev down0; ip link set down0 up`);
    inNs(rt, `${NO_OFFLOAD('up0')}; ${NO_OFFLOAD('down0')}; sysctl -qw net.ipv4.ip_forward=1; ip route add default via 10.${n}.1.1`);
    inNs(cl, `ip link set lo up; ip addr add 10.${n}.2.2/30 dev eth0; ip link set eth0 up; ${NO_OFFLOAD('eth0')}; ip route add default via 10.${n}.2.1`);
    sh(`ip route add 10.${n}.2.0/24 via 10.${n}.1.2; ip route add 10.${n}.3.0/24 via 10.${n}.1.2`);
  }
}

// The places a queue discipline goes, per party and direction.
const places = (n, dir) => (dir === 'down'
  ? { netem: { ns: null, dev: `r${n}` }, rate: { ns: `rt${n}`, dev: 'down0' } }
  : { netem: { ns: `cl${n}`, dev: 'eth0' }, rate: { ns: `rt${n}`, dev: 'up0' } });

const tc = ({ ns }, args) => sh(`${ns ? `ip netns exec ${ns} ` : ''}tc ${args}`);

export function setNetem(n, dir, { delayMs, loss }) {
  const at = places(n, dir).netem;
  tc(at, `qdisc change dev ${at.dev} root netem delay ${delayMs}ms loss ${loss}% limit 4000`);
}

function freshNetem(n, dir, spec) {
  const at = places(n, dir).netem;
  tc(at, `qdisc del dev ${at.dev} root 2>/dev/null || true`);
  tc(at, `qdisc add dev ${at.dev} root netem delay ${spec.delayMs}ms ${spec.jitterMs ? `${spec.jitterMs}ms` : ''} loss ${spec.loss}% limit 4000`);
}

function setRate(n, dir, rate) {
  const at = places(n, dir).rate;
  tc(at, `qdisc del dev ${at.dev} root 2>/dev/null || true`);
  if (!rate) return;
  const queue = Math.max(3200, Math.round((rate * 0.3) / 8));
  tc(at, `qdisc add dev ${at.dev} root handle 1: htb default 1`);
  tc(at, `class add dev ${at.dev} parent 1: classid 1:1 htb rate ${rate}bit ceil ${rate}bit burst 1600 cburst 1600 quantum 1514`);
  tc(at, `qdisc add dev ${at.dev} parent 1:1 handle 10: bfifo limit ${queue}`);
}

/** Every link back to 40 ms round trip and nothing else; `tested` then gets the condition. */
export function shape(tested, dir, spec) {
  for (const n of Object.values(PARTIES)) {
    for (const d of ['up', 'down']) {
      const own = n === tested;
      freshNetem(n, d, { delayMs: own ? spec.delayMs : 20, loss: own && d === dir ? spec.loss : 0, jitterMs: own && d === dir ? spec.jitterMs : 0 });
      setRate(n, d, own && d === dir ? spec.rate : 0);
    }
  }
}

// A healing link keeps its qdiscs and only has their figures changed, so that what is queued when
// it heals is delivered, as it is on a real link, and not thrown away.
const OPEN = { rate: 1_000_000_000, limit: 4_000_000, burst: 64_000 };

export function openLimit(n, dir) {
  const at = places(n, dir).rate;
  tc(at, `qdisc del dev ${at.dev} root 2>/dev/null || true`);
  tc(at, `qdisc add dev ${at.dev} root handle 1: htb default 1`);
  tc(at, `class add dev ${at.dev} parent 1: classid 1:1 htb rate ${OPEN.rate}bit ceil ${OPEN.rate}bit burst ${OPEN.burst} cburst ${OPEN.burst} quantum 1514`);
  tc(at, `qdisc add dev ${at.dev} parent 1:1 handle 10: bfifo limit ${OPEN.limit}`);
}

/** Set one direction's rate (0 for none), loss and delay without emptying its queues. */
export function limit(n, dir, { rate = 0, loss = 0, delayMs }) {
  const at = places(n, dir).rate;
  const [bits, burst, bytes] = rate ? [rate, 1600, Math.max(3200, Math.round((rate * 0.3) / 8))] : [OPEN.rate, OPEN.burst, OPEN.limit];
  tc(at, `class change dev ${at.dev} parent 1: classid 1:1 htb rate ${bits}bit ceil ${bits}bit burst ${burst} cburst ${burst} quantum 1514`);
  tc(at, `qdisc change dev ${at.dev} parent 1:1 handle 10: bfifo limit ${bytes}`);
  setNetem(n, dir, { delayMs, loss });
}

function qdisc(at) {
  const all = JSON.parse(tc(at, `-s -j qdisc show dev ${at.dev}`));
  const root = all.find((q) => q.root) || all[0];
  const leaf = all.find((q) => q.kind === 'bfifo');
  return { kind: root.kind, bytes: root.bytes, packets: root.packets, drops: (leaf || root).drops };
}

/** What passed and was dropped on the tested direction, and the bytes the far end received. */
export function counters(tested, dir) {
  const p = places(tested, dir);
  const far = dir === 'down' ? { ns: `cl${tested}`, dev: 'eth0', stat: 'rx' } : { ns: null, dev: `r${tested}`, stat: 'rx' };
  const stat = (s) => Number(sh(`${far.ns ? `ip netns exec ${far.ns} ` : ''}cat /sys/class/net/${far.dev}/statistics/${far.stat}_${s}`));
  const netem = qdisc(p.netem);
  const rate = qdisc(p.rate);
  return {
    wireBytes: stat('bytes'),
    wirePackets: stat('packets'),
    netemPackets: netem.packets,
    netemDrops: netem.drops,
    rateDrops: rate.kind === 'htb' ? rate.drops : 0,
  };
}

/** The client gets a different address, as a phone does when it changes network. */
export function newAddress(n) {
  inNs(`rt${n}`, `ip addr add 10.${n}.3.1/30 dev down0; ip addr del 10.${n}.2.1/30 dev down0`);
  inNs(`cl${n}`, `ip addr add 10.${n}.3.2/30 dev eth0; ip addr del 10.${n}.2.2/30 dev eth0; ip route replace default via 10.${n}.3.1`);
}

export function restoreAddress(n) {
  inNs(`rt${n}`, `ip addr add 10.${n}.2.1/30 dev down0 2>/dev/null; ip addr del 10.${n}.3.1/30 dev down0 2>/dev/null; true`);
  inNs(`cl${n}`, `ip addr add 10.${n}.2.2/30 dev eth0 2>/dev/null; ip addr del 10.${n}.3.2/30 dev eth0 2>/dev/null; ip route replace default via 10.${n}.2.1`);
}

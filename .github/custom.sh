export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
cargo test --release -q -p omnirtc-sfu a_bad_upload_is_asked -- --nocapture >o.txt 2>&1
grep -a -A8 "^error" o.txt | head -30
# one call's events, times in ms from its first
node -e '
const L=require("fs").readFileSync("o.txt","utf8").split("\n").map(l=>l.match(/^(REL|ASK|KEY) (ThreadId\(\d+\)) .*?tv_sec: (\d+), tv_nsec: (\d+)/)).filter(Boolean);
const by={};for(const [,k,id,s,n] of L)(by[id]??=[]).push([k,+s*1000+n/1e6]);
for(const e of Object.values(by).filter(e=>e.some(x=>x[0]==="REL")).slice(0,8)){const t0=e[0][1];console.log(e.slice(0,14).map(([k,t])=>k+"@"+(t-t0).toFixed(0)).join(" "))}'

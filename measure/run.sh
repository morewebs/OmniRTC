set -e
mkdir -p $HOME/m && (cd $HOME/m && npm install --no-audit --no-fund --loglevel=error puppeteer-core)
google-chrome --version
L='{"rid":"l","scaleResolutionDownBy":1,"maxFramerate":5,"scalabilityMode":"L1T1","active":true,"maxBitrate":'
LAYERS="{\"k60\":[${L}60000}],\"k100\":[${L}100000}],\"k150\":[${L}150000}],\"k250\":[${L}250000}],\"k400\":[${L}400000}],\"k800\":[${L}800000}]}"
export LAYERS
HINTS=text DEPS=$HOME/m timeout 1500 node measure/run.mjs | node -e 'require("readline").createInterface({input:process.stdin}).on("line",(l)=>{if(!l.startsWith("{"))return console.log(l);const x=JSON.parse(l),o=x.out[0];const f=(v)=>v==null?"-":Math.round(v*10)/10;console.log([x.codec,x.name,"kbps",f(o.kbps),"fps",f(o.fps),"key",x.keyBytes,f(x.keyPsnr),"scroll",x.scrollBytes,f(x.scrollPsnr),"still",x.stillBytes,"settled",f(x.settledPsnr),"gap",f(x.gapAfterScrollMs),f(x.maxGapMs),"enc",f(o.encodeMs),"n",x.scrollAll?.length].join(" "))})'

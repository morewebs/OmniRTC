# The camera before the screen only with room (omnirtc) against the unchanged client (eq), same machines.
mkdir -p variants/eq; cp -r packages/client/src variants/eq/; cp variants/before/media.js variants/eq/src/connection/media.js
SHARDS=5 ROUNDS="1 2 3 4 5 6" timeout 2400 bash bench/arena/run.sh 1 --contestants omnirtc,omnirtc-eq --directions up --conditions clean,1mbit,600kbit,300kbit,300kbit-loss10,step,burst 2>&1 | grep -iE "error|fail|took|engine" | tail -20
ls out

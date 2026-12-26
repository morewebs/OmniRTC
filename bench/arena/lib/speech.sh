#!/bin/bash
# The speech the speech conditions send: 24 sentences of the CMU ARCTIC corpus, two American
# voices (free for any use; see the corpus's COPYING), fetched at run time and pinned by hash.
#   bash speech.sh <out.wav>
set -euo pipefail
OUT=$1; DIR=$(dirname "$OUT")/arctic; mkdir -p "$DIR"
BASE=http://festvox.org/cmu_arctic/cmu_arctic
files=()
for i in $(seq -w 1 12); do
  for v in slt bdl; do
    f="$DIR/$v-$i.wav"
    [ -s "$f" ] || curl -sSf --retry 5 --retry-all-errors -o "$f" "$BASE/cmu_us_${v}_arctic/wav/arctic_a00$i.wav"
    files+=("$f")
  done
done
EXPECT=55f7f267515aa562
GOT=$(cat "${files[@]}" | sha256sum | cut -c1-16)
[ "$GOT" = "$EXPECT" ] || { echo "speech files changed: $GOT, expected $EXPECT"; exit 1; }
python3 "$(dirname "$0")/speech.py" make "$OUT" "${files[@]}"

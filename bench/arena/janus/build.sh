#!/bin/bash
# Janus, built from its pinned release as its documentation asks (the distribution's package is
# years behind). Only the videoroom plugin and the WebSocket transport.
#   bash build.sh deps             the packages it needs, apart, as only one apt may run at a time
#   bash build.sh <prefix>
set -euo pipefail
if [ "$1" = deps ]; then
  sudo apt-get update -qq
  sudo apt-get install -qy libjansson-dev libssl-dev libglib2.0-dev libopus-dev libogg-dev libconfig-dev libsrtp2-dev libnice-dev libwebsockets-dev pkg-config libtool automake gengetopt >/dev/null
  exit 0
fi
PREFIX=$1; VERSION=1.4.7; VENDOR=$(dirname "$PREFIX")/vendor
SRC=$(mktemp -d)
git -c advice.detachedHead=false clone -q --depth 1 --branch v$VERSION https://github.com/meetecho/janus-gateway "$SRC"
cp "$SRC/html/demos/janus.js" "$VENDOR/janus.js"
( cd "$SRC"; ./autogen.sh >/dev/null 2>&1
  ./configure --prefix="$PREFIX" --disable-data-channels --disable-rest --disable-rabbitmq --disable-mqtt --disable-nanomsg --disable-unix-sockets --disable-docs \
    --disable-plugin-audiobridge --disable-plugin-echotest --disable-plugin-recordplay --disable-plugin-sip --disable-plugin-nosip --disable-plugin-streaming --disable-plugin-textroom --disable-plugin-videocall >/dev/null
  make -s -j4 >/dev/null 2>&1 && make -s install >/dev/null )
echo "janus $VERSION"

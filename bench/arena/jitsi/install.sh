#!/bin/bash
# Jitsi Meet as its quick-install guide sets it up (web server, Prosody, Jicofo, Videobridge and
# the TURN server), from its own repository, pinned, on the name meet.arena. Two things a server
# on the public internet would have by itself are given to it here: a certificate the browser
# trusts (TURN over TLS does not take a self-signed one) that the TURN server can read, and leave
# for the TURN server to relay to the bridge, whose arena address is in a range it refuses.
#   bash install.sh <vendor directory>
set -euo pipefail
VENDOR=$1
MEET=2.0.11653-1; BRIDGE=2.3-388-g12f06af94-1; FOCUS=1.0-1251-1; WEB=1.0.9754-1
echo "10.99.0.1 meet.arena" | sudo tee -a /etc/hosts >/dev/null
curl -sSf https://download.jitsi.org/jitsi-key.gpg.key | sudo gpg --dearmor --yes -o /usr/share/keyrings/jitsi.gpg
echo 'deb [signed-by=/usr/share/keyrings/jitsi.gpg] https://download.jitsi.org stable/' | sudo tee /etc/apt/sources.list.d/jitsi.list >/dev/null
sudo apt-get update -qq
sudo debconf-set-selections <<'ANSWERS'
jitsi-videobridge2 jitsi-videobridge/jvb-hostname string meet.arena
jitsi-meet-web-config jitsi-meet/cert-choice select Generate a new self-signed certificate
ANSWERS
sudo DEBIAN_FRONTEND=noninteractive apt-get install -qy jitsi-meet=$MEET jitsi-videobridge2=$BRIDGE jicofo=$FOCUS \
  jitsi-meet-web=$WEB jitsi-meet-web-config=$WEB jitsi-meet-prosody=$WEB jitsi-meet-turnserver=$WEB libnss3-tools >/dev/null
# The certificate, from an authority made for this run and trusted by this machine's Chrome.
CA=$(mktemp -d)
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj '/CN=arena test authority' -keyout "$CA/ca.key" -out "$CA/ca.crt" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj /CN=meet.arena -keyout "$CA/leaf.key" -out "$CA/leaf.csr" 2>/dev/null
openssl x509 -req -in "$CA/leaf.csr" -CA "$CA/ca.crt" -CAkey "$CA/ca.key" -CAcreateserial -days 2 -out "$CA/leaf.crt" \
  -extfile <(printf 'subjectAltName=DNS:meet.arena\nextendedKeyUsage=serverAuth\n') 2>/dev/null
sudo cp "$CA/leaf.crt" /etc/jitsi/meet/meet.arena.crt
sudo cp "$CA/leaf.key" /etc/jitsi/meet/meet.arena.key
sudo chgrp turnserver /etc/jitsi/meet/meet.arena.key
sudo chmod 640 /etc/jitsi/meet/meet.arena.key
mkdir -p "$HOME/.pki/nssdb"
[ -f "$HOME/.pki/nssdb/cert9.db" ] || certutil -N --empty-password -d "sql:$HOME/.pki/nssdb"
certutil -A -d "sql:$HOME/.pki/nssdb" -n arena -t C,, -i "$CA/ca.crt"
echo 'allowed-peer-ip=10.99.0.1' | sudo tee -a /etc/turnserver.conf >/dev/null
# Something else on a CI machine holds port 443 of one loopback address, so the web server is
# bound to the arena's server address instead of all of them.
sudo grep -rlE 'listen +(\[::\]:)?443' /etc/nginx/ | while read -r f; do
  sudo sed -i -E 's/^(\s*)listen +443/\1listen 10.99.0.1:443/; /listen +\[::\]:443/d' "$(sudo readlink -f "$f")"
done
# The arena starts them fresh for every call.
sudo systemctl stop jitsi-videobridge2 jicofo prosody coturn nginx
cp /usr/share/jitsi-meet/libs/lib-jitsi-meet.min.js "$VENDOR/lib-jitsi-meet.min.js"
sudo cat /etc/jitsi/meet/meet.arena-config.js > "$VENDOR/jitsi-config.js"
echo "jitsi-meet $MEET, videobridge $BRIDGE, jicofo $FOCUS"

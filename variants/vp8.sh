# The same engine with the camera kept in VP8: the fallback, and what AV1 is measured against.
mkdir -p variants/vp8; cp -r packages/client/src variants/vp8/; sed -i "s/preferCodecs(this.videoTx, 'video', [^;]*;/preferCodecs(this.videoTx, 'video', ['vp8', 'rtx']);/" variants/vp8/src/connection/media.js; grep -n "preferCodecs(this.videoTx" variants/vp8/src/connection/media.js

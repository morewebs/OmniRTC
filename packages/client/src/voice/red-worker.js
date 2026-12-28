// The sender transform of MediaConnection's `redundancy` option.
import { Redundancy } from './red.js';

const redundancy = new Redundancy();
onmessage = ({ data }) => {
  if (data.reset) redundancy.reset();
  else if (data.lean !== undefined) redundancy.lean = data.lean;
  else redundancy.report(data);
};
onrtctransform = ({ transformer }) => {
  const work = new TransformStream({
    transform(frame, controller) {
      const data = new Uint8Array(frame.data);
      const metadata = frame.getMetadata();
      const out = redundancy.frame(data, metadata, metadata.rtpTimestamp ?? frame.timestamp);
      if (out !== data) frame.data = out.slice().buffer;
      controller.enqueue(frame);
    },
  });
  // A broken pipe sends nothing: said aloud, so that the page takes the transform off.
  transformer.readable.pipeThrough(work).pipeTo(transformer.writable).catch((error) => reportError(error));
};
postMessage('ready');

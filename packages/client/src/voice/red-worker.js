// The sender transform of MediaConnection's `redundancy` option.
import { Redundancy } from './red.js';

const redundancy = new Redundancy();
onmessage = ({ data }) => (data.reset ? redundancy.reset() : redundancy.report(data));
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
  transformer.readable.pipeThrough(work).pipeTo(transformer.writable).catch(() => {});
};

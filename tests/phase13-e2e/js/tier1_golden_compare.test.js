'use strict';
// The screenshot comparison itself: encode two tiny PNGs and diff them. No build needed.
const assert = require('assert');
const zlib = require('zlib');
const { decodePng, difference } = require('../golden');

/** Encode RGBA rows with the "sub" filter; CRCs are not checked by the decoder. */
function encode(width, height, pixels) {
  const chunk = (type, body) => {
    const head = Buffer.alloc(8);
    head.writeUInt32BE(body.length, 0);
    head.write(type, 4, 'ascii');
    return Buffer.concat([head, body, Buffer.alloc(4)]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  const stride = width * 4;
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    raw[y * (stride + 1)] = 1;
    for (let x = 0; x < stride; x++) {
      const left = x >= 4 ? pixels[y * stride + x - 4] : 0;
      raw[y * (stride + 1) + 1 + x] = (pixels[y * stride + x] - left) & 0xff;
    }
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

const pixels = Buffer.from([10, 20, 30, 255, 200, 100, 50, 255, 0, 0, 0, 255, 255, 255, 255, 255]);
const original = decodePng(encode(2, 2, pixels));
assert.deepStrictEqual([...original.pixels], [...pixels]);
assert.strictEqual(difference(original, original), 0);

const changed = Buffer.from(pixels);
changed[0] = 200;
assert.strictEqual(difference(original, decodePng(encode(2, 2, changed))), 0.25);
assert.strictEqual(difference(original, decodePng(encode(1, 2, pixels.subarray(0, 8)))), 1);
console.log('ok screenshot comparison');

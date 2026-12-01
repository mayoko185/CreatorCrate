// Test preload (node --import) for the codec adapter: reports on standard
// error each resize Sharp accepts and each resizing pipeline Sharp executes,
// with its output box, so a test can tell a resize refused before it ran
// from one refused only when its result was decoded.
import process from 'node:process';
import sharp from 'sharp';

const { resize, toBuffer } = sharp.prototype;
sharp.prototype.resize = function traced(...args) {
  const image = resize.apply(this, args);
  process.stderr.write(`trace: resize ${this.options.width}x${this.options.height} accepted\n`);
  return image;
};
sharp.prototype.toBuffer = function traced(...args) {
  const { width, height } = this.options;
  if (width > 0 || height > 0) process.stderr.write(`trace: resize ${width}x${height} executed\n`);
  return toBuffer.apply(this, args);
};

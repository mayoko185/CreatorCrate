// Test-only stand-in for src/native/codec-adapter.js, named by tests through
// `qualifyJobs.codec.adapter`. Its `zip_encode` writes the genuine streamed
// ZIP of the prepared entries made malformed, and still exits 0, so the worker
// must reject the output by validating it. By default the last 22 bytes (the
// end of central directory record) are left out; when the first entry is named
// `fault-descriptor-crc.jpg`, the archive is complete but one bit of the last
// entry's data descriptor CRC is flipped; when it is named `fault-unflagged.jpg`,
// the first entry's descriptor flag is cleared in both its local header and its
// directory record, leaving the local CRC and size placeholders zero. Its
// `watermark_render` writes only the start of a PNG (signature and part of
// the header chunk) and exits 0. Every other operation delegates to the real
// adapter.
import { fstatSync, readSync } from 'node:fs';
import process from 'node:process';
import { Readable, Writable } from 'node:stream';
import { streamZipArchive } from '../../src/services/archive-processing.js';

const operation = process.argv[2];
if (operation === 'watermark_render') {
  process.stdout.write(Buffer.from('89504e470d0a1a0a0000000d494844520000', 'hex'));
} else if (operation !== 'zip_encode') {
  await import('../../src/native/codec-adapter.js');
} else {
  const size = fstatSync(0).size;
  const read = (position, length) => {
    const buffer = Buffer.alloc(length);
    readSync(0, buffer, 0, length, position);
    return buffer;
  };
  const manifestBytes = read(size - 4, 4).readUInt32BE(0);
  const { entries } = JSON.parse(read(size - 4 - manifestBytes, manifestBytes).toString('utf8'));
  let offset = 0;
  const placed = entries.map(({ name, size: length }) => {
    const data = read(offset, length);
    offset += length;
    return { name, open: () => Readable.from(length ? [data] : []) };
  });
  const chunks = [];
  await streamZipArchive(new Writable({ write(chunk, _, done) { chunks.push(chunk); done(); } }), placed);
  const archive = Buffer.concat(chunks);
  if (entries[0].name === 'fault-unflagged.jpg') {
    const directory = archive.readUInt32LE(archive.length - 22 + 16);
    archive.writeUInt16LE(archive.readUInt16LE(6) & ~0x8, 6);
    archive.writeUInt16LE(archive.readUInt16LE(directory + 8) & ~0x8, directory + 8);
    process.stdout.write(archive);
  } else if (entries[0].name === 'fault-descriptor-crc.jpg') {
    // yazl writes no archive comment, so the end record is the last 22 bytes;
    // the last 16-byte descriptor ends where the central directory begins.
    const directory = archive.readUInt32LE(archive.length - 22 + 16);
    archive[directory - 16 + 4] ^= 0x01;
    process.stdout.write(archive);
  } else {
    process.stdout.write(archive.subarray(0, archive.length - 22));
  }
}

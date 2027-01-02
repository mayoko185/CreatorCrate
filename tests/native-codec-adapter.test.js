// The fixed codec adapter (src/native/codec-adapter.js) run as the native
// worker runs it: the operation and the value the worker expects, a private
// prepared file as standard input, encoded bytes or a listing on standard
// output. Also covers the shared
// streamed ZIP encoder it uses (streamZipArchive) against the existing
// buffered Archive writer (writeArchiveFile).
import { spawn, spawnSync } from 'node:child_process';
import { createHash, randomFillSync } from 'node:crypto';
import { once } from 'node:events';
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Readable, Writable } from 'node:stream';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import yauzl from 'yauzl';
import yazl from 'yazl';
import { streamZipArchive, writeArchiveFile } from '../src/services/archive-processing.js';
import { KRITA_PREVIEW_LIMITS } from '../src/storage/krita-preview-extractor.js';
import { makeZip } from './helpers/zip-fixture.js';

const ADAPTER = fileURLToPath(new URL('../src/native/codec-adapter.js', import.meta.url));
const MIB = 1024 * 1024;
const UT_MTIME = 315_532_800;

const created = [];
function scratch() {
  const dir = mkdtempSync(path.join(tmpdir(), 'creatorcrate-codec-adapter-'));
  created.push(dir);
  return dir;
}
afterEach(() => {
  while (created.length) rmSync(created.pop(), { recursive: true, force: true });
});

// Deterministic, poorly compressible bytes.
function pattern(length, seed = 1) {
  const bytes = Buffer.alloc(length);
  let state = seed * 0x9e3779b9 >>> 0 || 1;
  for (let i = 0; i < length; i++) {
    state ^= state << 13; state >>>= 0;
    state ^= state >>> 17;
    state ^= state << 5; state >>>= 0;
    bytes[i] = state & 0xff;
  }
  return bytes;
}

// The prepared input layout the worker writes.
function prepare(dir, entries, { manifest } = {}) {
  const file = path.join(dir, `prepared-${created.length}-${Math.random().toString(16).slice(2)}`);
  const json = Buffer.from(manifest ?? JSON.stringify({ entries: entries.map(({ name, data }) => ({ name, size: data.length })) }));
  const length = Buffer.alloc(4);
  length.writeUInt32BE(json.length);
  writeFileSync(file, Buffer.concat([...entries.map(({ data }) => data), json, length]));
  return file;
}

// The manifest length the worker passes with the prepared input of `entries`.
const manifestLength = (entries) => String(Buffer.byteLength(
  JSON.stringify({ entries: entries.map(({ name, data }) => ({ name, size: data.length })) }),
));

// The ZIP of `entries` as the worker has the adapter encode it.
const encodeZip = (dir, entries) => run('zip_encode', prepare(dir, entries), [manifestLength(entries)]);

function run(operation, inputFile, extraArgs = []) {
  const fd = openSync(inputFile, 'r');
  try {
    const result = spawnSync(process.execPath, [ADAPTER, ...(operation === undefined ? [] : [operation]), ...extraArgs], {
      stdio: [fd, 'pipe', 'pipe'], maxBuffer: 512 * MIB,
    });
    return { status: result.status, stdout: result.stdout, stderr: result.stderr.toString('utf8') };
  } finally {
    closeSync(fd);
  }
}

// Compared as digests: deep equality of multi-MiB buffers is very slow in vitest.
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');

function readZip(buffer) {
  return new Promise((resolve, reject) => {
    yauzl.fromBuffer(buffer, { lazyEntries: true }, (err, zip) => {
      if (err) return reject(err);
      const entries = [];
      zip.on('error', reject);
      zip.on('entry', (entry) => {
        zip.openReadStream(entry, (streamError, stream) => {
          if (streamError) return reject(streamError);
          const chunks = [];
          stream.on('error', reject);
          stream.on('data', (chunk) => chunks.push(chunk));
          stream.on('end', () => {
            const ut = entry.extraFields.find(({ id }) => id === 0x5455);
            entries.push({
              name: entry.fileName,
              data: digest(Buffer.concat(chunks)),
              method: entry.compressionMethod,
              flags: entry.generalPurposeBitFlag,
              mode: (entry.externalFileAttributes >>> 16) & 0xffff,
              crc32: entry.crc32,
              compressedSize: entry.compressedSize,
              mtime: ut ? ut.data.readInt32LE(1) : null,
              dosDate: entry.lastModFileDate,
              dosTime: entry.lastModFileTime,
            });
            zip.readEntry();
          });
        });
      });
      zip.on('end', () => resolve(entries));
      zip.readEntry();
    });
  });
}

const ENTRIES = [
  { name: 'page_10.jpg', data: pattern(3 * MIB + 7, 3) },
  { name: 'empty.jpg', data: Buffer.alloc(0) },
  { name: 'nested/ünï cödé page.webp', data: Buffer.from('compressible '.repeat(50_000)) },
  { name: 'page_02.jpg', data: Buffer.from('small') },
];
// The count the worker passes when it lists an archive of ENTRIES.
const COUNT = [String(ENTRIES.length)];

describe('codec adapter zip_encode', () => {
  it('streams the prepared entries as a ZIP with the existing Archive entry encoding', async () => {
    const dir = scratch();
    const result = encodeZip(dir, ENTRIES);
    expect(result.stderr).toBe('');
    expect(result.status).toBe(0);
    const streamed = await readZip(result.stdout);
    expect(streamed.map(({ name }) => name)).toEqual(ENTRIES.map(({ name }) => name));
    for (const [index, entry] of streamed.entries()) {
      expect(entry.data).toBe(digest(ENTRIES[index].data));
      expect(entry).toMatchObject({ method: 8, mode: 0o100664, mtime: UT_MTIME });
      // Sizes and CRC follow the data in a descriptor.
      expect(entry.flags & 0x8).toBe(0x8);
    }

    // The buffered production writer: same names, order, compressed data,
    // CRC, mode and timestamps; only the descriptor flag differs.
    const buffered = path.join(dir, 'buffered.cbz');
    await writeArchiveFile(buffered, 'cbz', ENTRIES.map(({ name, data }) => ({ name, buffer: data })));
    const reference = await readZip(readFileSync(buffered));
    expect(streamed.map(({ flags, ...rest }) => rest)).toEqual(reference.map(({ flags, ...rest }) => rest));
    expect(reference.every(({ flags }) => (flags & 0x8) === 0)).toBe(true);
  });

  it.each([
    ['a bad manifest length', () => Buffer.from([0xff, 0xff, 0xff, 0xff])],
    ['a manifest that is not JSON', (dir) => readFileSync(prepare(dir, [], { manifest: '{nope' }))],
    ['sizes that do not add up', (dir) => {
      const bytes = readFileSync(prepare(dir, [{ name: 'a', data: Buffer.from('abc') }]));
      return Buffer.concat([Buffer.from('x'), bytes]);
    }],
    ['no entries', (dir) => readFileSync(prepare(dir, []))],
    ['an entry without a name', (dir) => readFileSync(prepare(dir, [{ name: '', data: Buffer.from('a') }]))],
    ['an unsafe entry name', (dir) => readFileSync(prepare(dir, [{ name: '../escape', data: Buffer.from('a') }]))],
    ['too short an input', () => Buffer.from([0])],
  ])('fails with status 1 and no archive for %s', (_, make) => {
    const dir = scratch();
    const file = path.join(dir, 'input');
    const bytes = make(dir);
    writeFileSync(file, bytes);
    // The worker's length agrees with the trailer, so a later check refuses.
    const expected = bytes.length >= 4 ? bytes.readUInt32BE(bytes.length - 4) : 0;
    const result = run('zip_encode', file, [String(expected)]);
    expect(result.status).toBe(1);
    expect(result.stderr).toMatch(/^codec-adapter zip_encode: /);
    // Nothing that could pass for a complete archive.
    expect(result.stdout.includes(Buffer.from([0x50, 0x4b, 0x05, 0x06]))).toBe(false);
  });
});

describe('codec adapter listings', () => {
  it('lists and verifies a streamed archive and a buffered production archive', async () => {
    const dir = scratch();
    const encoded = path.join(dir, 'encoded.zip');
    writeFileSync(encoded, encodeZip(dir, ENTRIES).stdout);
    const buffered = path.join(dir, 'buffered.zip');
    await writeArchiveFile(buffered, 'zip', ENTRIES.map(({ name, data }) => ({ name, buffer: data })));
    const bufferedCbz = path.join(dir, 'buffered.cbz');
    await writeArchiveFile(bufferedCbz, 'cbz', ENTRIES.map(({ name, data }) => ({ name, buffer: data })));
    for (const file of [encoded, buffered, bufferedCbz]) {
      for (const operation of ['zip_inspect', 'zip_verify']) {
        const result = run(operation, file, COUNT);
        expect(result.stderr).toBe('');
        expect(result.status).toBe(0);
        const { entries } = JSON.parse(result.stdout.toString('utf8'));
        expect(entries.map(({ name, size }) => [name, size])).toEqual(ENTRIES.map(({ name, data }) => [name, data.length]));
        for (const entry of entries) expect(entry).toMatchObject({ method: 8, mode: 0o100664, mtime: UT_MTIME });
      }
    }
  }, 60_000);

  it('detects corrupt and incomplete archives', () => {
    const dir = scratch();
    const archive = encodeZip(dir, ENTRIES).stdout;
    // A flipped byte inside the first entry's compressed data: the directory
    // is intact, so only decompression with the CRC check notices.
    const corrupt = Buffer.from(archive);
    corrupt[1000] ^= 0xff;
    const corruptFile = path.join(dir, 'corrupt.zip');
    writeFileSync(corruptFile, corrupt);
    expect(run('zip_inspect', corruptFile, COUNT).status).toBe(0);
    const verified = run('zip_verify', corruptFile, COUNT);
    expect(verified.status).toBe(1);
    expect(verified.stderr).toMatch(/^codec-adapter zip_verify: /);

    for (const cut of [archive.length - 1, archive.length - 30, Math.floor(archive.length / 2), 0]) {
      const truncated = path.join(dir, `truncated-${cut}.zip`);
      writeFileSync(truncated, archive.subarray(0, cut));
      for (const operation of ['zip_inspect', 'zip_verify']) {
        const result = run(operation, truncated, COUNT);
        expect(result.status, `${operation} at ${cut}`).toBe(1);
        expect(result.stdout.length).toBe(0);
      }
    }
  }, 60_000);

  // Both listing operations, expecting `count` entries, refuse `archive` with
  // a message from the given check.
  function expectRefused(dir, archive, message, label, count = ENTRIES.length) {
    const file = path.join(dir, `refused-${Math.random().toString(16).slice(2)}.zip`);
    writeFileSync(file, archive);
    for (const operation of ['zip_inspect', 'zip_verify']) {
      const result = run(operation, file, [String(count)]);
      expect(result.status, `${label}: ${operation} ${result.stderr}`).toBe(1);
      expect(result.stdout.length, label).toBe(0);
      expect(result.stderr, label).toMatch(new RegExp(`^codec-adapter ${operation}: ${message}`));
    }
  }

  // Nine adapter processes run one after another; their time depends on what
  // else the machine runs, so the default 5 s timeout is not a meaningful bound.
  it('refuses streamed archives whose data descriptors are malformed', async () => {
    const dir = scratch();
    const archive = encodeZip(dir, ENTRIES).stdout;
    // yazl writes no archive comment, so the end record is the last 22 bytes; the
    // last entry's 16-byte descriptor ends where the central directory begins.
    const directory = archive.readUInt32LE(archive.length - 22 + 16);
    const last = directory - 16;
    const [first] = await readZip(archive);
    const firstDescriptor = 30 + Buffer.byteLength(ENTRIES[0].name) + first.compressedSize;
    expect(archive.readUInt32LE(firstDescriptor)).toBe(0x08074b50);
    const flipped = (offset) => {
      const copy = Buffer.from(archive);
      copy[offset] ^= 0x01;
      return copy;
    };
    // Removes bytes before the central directory and moves its recorded offset to match.
    const without = (at, count) => {
      const copy = Buffer.concat([archive.subarray(0, at), archive.subarray(at + count)]);
      copy.writeUInt32LE(directory - count, copy.length - 22 + 16);
      return copy;
    };
    const localFlag = Buffer.from(archive);
    localFlag.writeUInt16LE(localFlag.readUInt16LE(6) & ~0x8, 6);
    const disagrees = 'entry "page_02\\.jpg" has a data descriptor that disagrees with the directory';
    for (const [label, corrupt, message] of [
      ['descriptor CRC', flipped(last + 4), disagrees],
      ['first entry descriptor CRC', flipped(firstDescriptor + 4), 'entry "page_10\\.jpg" has a data descriptor that disagrees'],
      ['compressed size', flipped(last + 8), disagrees],
      ['uncompressed size', flipped(last + 12), disagrees],
      ['signature', flipped(last), disagrees],
      ['missing descriptor', without(last, 16), 'entry "page_02\\.jpg" has no complete data descriptor'],
      ['truncated descriptor', without(last + 8, 8), 'entry "page_02\\.jpg" has no complete data descriptor'],
      ['local descriptor flag', localFlag, 'entry "page_10\\.jpg" has local and directory flags that disagree'],
    ]) {
      expectRefused(dir, corrupt, message, label);
    }
  }, 60_000);

  it('checks the ZIP64 form of a streamed data descriptor', async () => {
    const dir = scratch();
    const zip = new yazl.ZipFile();
    const data = pattern(100_000, 7);
    zip.addReadStream(Readable.from([data]), 'z64.jpg', { compress: true, forceZip64Format: true });
    zip.end();
    const archive = Buffer.concat(await zip.outputStream.toArray());
    const file = path.join(dir, 'zip64.zip');
    writeFileSync(file, archive);
    for (const operation of ['zip_inspect', 'zip_verify']) {
      const result = run(operation, file, ['1']);
      expect(result.stderr).toBe('');
      expect(JSON.parse(result.stdout.toString('utf8')).entries).toMatchObject([{ name: 'z64.jpg', size: data.length }]);
    }
    const last = archive.readUInt32LE(archive.length - 22 + 16) - 24;
    expect(archive.readUInt32LE(last)).toBe(0x08074b50);
    for (const [label, offset] of [['CRC', 4], ['compressed size', 8], ['uncompressed size', 16], ['size high bytes', 23]]) {
      const corrupt = Buffer.from(archive);
      corrupt[last + offset] ^= 0x01;
      expectRefused(dir, corrupt, 'entry "z64\\.jpg" has a data descriptor that disagrees', label, 1);
    }
  }, 60_000);

  async function bufferedZip(entries, options = {}) {
    const zip = new yazl.ZipFile();
    for (const { name, data } of entries) zip.addBuffer(data, name, { compress: true, ...options });
    zip.end();
    return Buffer.concat(await zip.outputStream.toArray());
  }

  // Rewrites the only entry of a buffered archive to the general local ZIP64
  // form: both sizes 0xffffffff in the header, the actual values in its own
  // ZIP64 extra field. yazl writes no local extra field, so the 20 inserted
  // bytes move only the central directory offset in the end record.
  function withLocalZip64(archive, { size, compressedSize }) {
    const nameLength = archive.readUInt16LE(26);
    expect(archive.readUInt16LE(28)).toBe(0);
    const header = Buffer.from(archive.subarray(0, 30 + nameLength));
    header.writeUInt32LE(0xffffffff, 18);
    header.writeUInt32LE(0xffffffff, 22);
    header.writeUInt16LE(20, 28);
    const extra = Buffer.alloc(20);
    extra.writeUInt16LE(0x0001, 0);
    extra.writeUInt16LE(16, 2);
    extra.writeBigUInt64LE(BigInt(size), 4);
    extra.writeBigUInt64LE(BigInt(compressedSize), 12);
    const rewritten = Buffer.concat([header, extra, archive.subarray(30 + nameLength)]);
    const end = rewritten.length - 22;
    rewritten.writeUInt32LE(rewritten.readUInt32LE(end + 16) + 20, end + 16);
    return rewritten;
  }

  it('checks the local CRC and sizes of entries without a data descriptor', async () => {
    const dir = scratch();
    const disagrees = 'entry "page_10\\.jpg" has a local CRC or size that disagrees with the directory';

    // A streamed archive with the descriptor flag cleared in both the local
    // header and the directory record leaves the local placeholders zero.
    const streamed = encodeZip(dir, ENTRIES).stdout;
    const directory = streamed.readUInt32LE(streamed.length - 22 + 16);
    expect(streamed.readUInt32LE(directory)).toBe(0x02014b50);
    const unflagged = Buffer.from(streamed);
    unflagged.writeUInt16LE(unflagged.readUInt16LE(6) & ~0x8, 6);
    unflagged.writeUInt16LE(unflagged.readUInt16LE(directory + 8) & ~0x8, directory + 8);
    expectRefused(dir, unflagged, disagrees, 'descriptor flag cleared in both');

    const buffered = await bufferedZip(ENTRIES);
    expect(buffered.readUInt16LE(6) & 0x8).toBe(0);
    for (const [label, offset] of [['local CRC', 14], ['local compressed size', 18], ['local uncompressed size', 22]]) {
      const corrupt = Buffer.from(buffered);
      corrupt[offset] ^= 0x01;
      expectRefused(dir, corrupt, disagrees, label);
    }
  });

  it('accepts the supported local representations of buffered entries', async () => {
    const dir = scratch();
    const data = pattern(100_000, 5);
    const archives = [
      ['buffered', await bufferedZip(ENTRIES), ENTRIES],
      // yazl's forced ZIP64 entry: ZIP64 directory record, actual local sizes.
      ['buffered forced ZIP64', await bufferedZip(ENTRIES, { forceZip64Format: true }), ENTRIES],
    ];
    const single = await bufferedZip([{ name: 'z64.jpg', data }], { forceZip64Format: true });
    const [{ compressedSize }] = await readZip(single);
    const localZip64 = withLocalZip64(single, { size: data.length, compressedSize });
    archives.push(['local ZIP64 sizes', localZip64, [{ name: 'z64.jpg', data }]]);
    for (const [label, archive, entries] of archives) {
      const file = path.join(dir, `${label.replaceAll(' ', '-')}.zip`);
      writeFileSync(file, archive);
      for (const operation of ['zip_inspect', 'zip_verify']) {
        const result = run(operation, file, [String(entries.length)]);
        expect(result.stderr, `${label}: ${operation}`).toBe('');
        expect(result.status, `${label}: ${operation}`).toBe(0);
        expect(JSON.parse(result.stdout.toString('utf8')).entries.map(({ name, size }) => [name, size]))
          .toEqual(entries.map(({ name, data: bytes }) => [name, bytes.length]));
      }
    }

    // The same local ZIP64 field with a value that disagrees, or too short
    // to hold both sizes.
    const zip64Disagrees = 'entry "z64\\.jpg" has a local CRC or size that disagrees with the directory';
    expectRefused(dir, withLocalZip64(single, { size: data.length + 1, compressedSize }), zip64Disagrees, 'local ZIP64 size', 1);
    expectRefused(dir, withLocalZip64(single, { size: data.length, compressedSize: compressedSize - 1 }), zip64Disagrees, 'local ZIP64 compressed size', 1);
    const short = Buffer.from(localZip64);
    short.writeUInt16LE(8, 30 + 'z64.jpg'.length + 2);
    expectRefused(dir, short, 'entry "z64\\.jpg" has a local ZIP64 field without both sizes', 'short local ZIP64 field', 1);
  }, 60_000);

  // Names yazl writes but CreatorCrate's Archive reader rules refuse.
  it.each([
    ['an exact duplicate', ['a.jpg', 'a.jpg'], 'Archive contains duplicate member paths'],
    ['a case duplicate', ['A.jpg', 'a.jpg'], 'Archive contains member paths that differ only by case or normalization'],
    ['an NFC duplicate', ['caf\u00e9.jpg', 'cafe\u0301.jpg'], 'Archive contains member paths that differ only by case or normalization'],
    ['a file that is a directory of another', ['pages', 'pages/001.jpg'], 'Archive uses a member path as both a file and a directory'],
    ['the same in the other order', ['pages/001.jpg', 'x.jpg', 'pages'], 'Archive uses a member path as both a file and a directory'],
    ['a case-variant ancestor', ['pages', 'Pages/001.jpg'], 'Archive uses a member path as both a file and a directory'],
    ['an NFC-variant ancestor', ['caf\u00e9', 'cafe\u0301/001.jpg'], 'Archive uses a member path as both a file and a directory'],
    ['a deeper ancestor', ['a/b/c', 'A/b/C/d/e.jpg'], 'Archive uses a member path as both a file and a directory'],
  ])('refuses %s', async (_, names, message) => {
    const dir = scratch();
    const zip = new yazl.ZipFile();
    for (const name of names) zip.addBuffer(Buffer.from(name), name, { compress: true });
    zip.end();
    expectRefused(dir, Buffer.concat(await zip.outputStream.toArray()), message, names.join(' + '), names.length);
  });

  it('refuses a drive-qualified member name', async () => {
    const dir = scratch();
    const zip = new yazl.ZipFile();
    zip.addBuffer(Buffer.from('x'), 'C_/abs.jpg');
    zip.end();
    const archive = Buffer.concat(await zip.outputStream.toArray());
    // The name appears once in the local header and once in the directory record.
    const name = Buffer.from('C_/abs.jpg');
    for (let at = archive.indexOf(name); at >= 0; at = archive.indexOf(name, at + 1)) archive[at + 1] = 0x3a;
    expect(archive.includes(Buffer.from('C:/abs.jpg'))).toBe(true);
    const file = path.join(dir, 'drive.zip');
    writeFileSync(file, archive);
    for (const operation of ['zip_inspect', 'zip_verify']) {
      const result = run(operation, file, ['1']);
      expect(result.status).toBe(1);
      expect(result.stdout.length).toBe(0);
    }
  });
});

describe('codec adapter krita_merged_probe', () => {
  function probe(document, bytes = document.length) {
    const file = path.join(scratch(), 'input');
    writeFileSync(file, document);
    return run('krita_merged_probe', file, [String(bytes)]);
  }
  const merged = { name: 'mergedimage.png', data: 'merged' };
  const thumbnail = { name: 'preview.png', data: 'small' };

  it.each([
    ['a merged image', [thumbnail, merged], 'merged'],
    ['a deflated merged image', [{ ...merged, compression: 'deflate' }], 'merged'],
    ['a thumbnail alone', [thumbnail], 'thumbnail'],
    ['neither', [{ name: 'maindoc.xml', data: '<DOC/>' }], null],
    ['an encrypted merged image', [{ ...merged, flags: 0x801 }, thumbnail], null],
    ['a merged image by another method', [{ ...merged, compressionMethod: 12 }], null],
    ['a merged image that claims too much', [{ ...merged, uncompressedSize: KRITA_PREVIEW_LIMITS.maxUncompressedBytes + 1 }], null],
    ['a merged image that inflates beyond its claim', [{ ...merged, compression: 'deflate', data: 'm'.repeat(5000), uncompressedSize: 50 }], null],
    ['a merged image that would inflate absurdly', [{ ...merged, compression: 'deflate', data: Buffer.alloc(4 * MIB) }], null],
    ['too many entries', Array.from({ length: KRITA_PREVIEW_LIMITS.maxEntries + 1 }, () => merged), null],
  ])('tells of a document with %s', (_, entries, quality) => {
    const { status, stdout, stderr } = probe(makeZip(entries));
    expect([status, stdout.toString('utf8'), stderr]).toEqual([0, JSON.stringify({ quality }), '']);
  });

  it('tells of what is no readable document, and fails for one that is not the one it was given', () => {
    const document = makeZip([thumbnail, merged]);
    for (const broken of [Buffer.from('no archive'), document.subarray(0, document.length - 30), Buffer.alloc(0)]) {
      const { status, stdout } = probe(broken);
      expect([status, stdout.toString('utf8')]).toEqual([0, '{"quality":null}']);
    }
    const { status, stdout, stderr } = probe(document, document.length - 1);
    expect([status, stdout.length]).toEqual([1, 0]);
    expect(stderr).toMatch(/^codec-adapter krita_merged_probe: the document has/);
  });

  it('names no path and needs the size', () => {
    const file = path.join(scratch(), 'input');
    writeFileSync(file, makeZip([merged]));
    for (const extra of [[], [file], ['1', '2']]) expect(run('krita_merged_probe', file, extra).status).toBe(2);
  });
});

describe('codec adapter operation selection', () => {
  it.each([[undefined], ['zip_list'], ['ZIP_ENCODE'], ['zip_encode', ['extra']], ['--eval'], ['watermark']])(
    'rejects operation %s with a usage error',
    (operation, extra = []) => {
      const dir = scratch();
      const result = run(operation, prepare(dir, ENTRIES), extra);
      expect(result.status).toBe(2);
      expect(result.stdout.length).toBe(0);
      expect(result.stderr).toBe('usage: codec-adapter.js zip_encode <manifest-bytes> | zip_inspect <entries>'
        + ' | zip_verify [<entries>] | watermark_prepare <header-bytes> | watermark_render <header-bytes>'
        + ' | image_inspect | archive_render | convert_render <header-bytes>'
        + ' | prompt_edit <header-bytes> | sevenzip_encode <manifest-bytes> | krita_merged_probe <bytes>\n');
    },
  );
});

describe('streamZipArchive', () => {
  it('opens one entry at a time, in order, only when the encoder reaches it', async () => {
    const events = [];
    let open = 0;
    let maxOpen = 0;
    const entries = ENTRIES.map(({ name, data }) => ({
      name,
      open: () => {
        events.push(`open ${name}`);
        open += 1;
        maxOpen = Math.max(maxOpen, open);
        const stream = Readable.from(data.length ? [data.subarray(0, 1000), data.subarray(1000)] : []);
        stream.on('end', () => { open -= 1; });
        return stream;
      },
    }));
    const chunks = [];
    await streamZipArchive(new Writable({ write(chunk, _, done) { chunks.push(chunk); done(); } }), entries);
    expect(events).toEqual(ENTRIES.map(({ name }) => `open ${name}`));
    expect(maxOpen).toBe(1);
    const read = await readZip(Buffer.concat(chunks));
    expect(read.map(({ data }) => data)).toEqual(ENTRIES.map(({ data }) => digest(data)));
  });

  // Records every open, whether it came after the encoder's promise rejected,
  // and every error the opened streams emit.
  function tracked(sources) {
    const state = { opened: [], afterRejection: [], errors: [], streams: [], rejected: false };
    const entries = sources.map(([name, make]) => ({
      name,
      open: () => {
        state.opened.push(name);
        if (state.rejected) state.afterRejection.push(name);
        const stream = make();
        stream.on('error', (err) => state.errors.push(err));
        state.streams.push(stream);
        return stream;
      },
    }));
    const encode = (output) => streamZipArchive(output, entries).catch((err) => {
      state.rejected = true;
      throw err;
    });
    return { state, encode };
  }

  const BLOCK = pattern(64 * 1024, 9);
  const endless = () => new Readable({ read() { this.push(BLOCK); } });
  const closed = (stream) => (stream.closed ? Promise.resolve() : Promise.race([
    once(stream, 'close'), delay(2000).then(() => { throw new Error('the entry stream was never closed'); }),
  ]));

  it('rejects when an entry stream fails and opens no later entry', async () => {
    const { state, encode } = tracked([
      ['a', () => new Readable({ read() { this.destroy(new Error('source vanished')); } })],
      ['b', () => Readable.from([Buffer.from('b')])],
    ]);
    await expect(encode(new Writable({ write(_, __, done) { done(); } }))).rejects.toThrow('source vanished');
    await delay(50);
    expect(state.opened).toEqual(['a']);
  });

  it('rejects when an entry cannot be opened and opens no later entry', async () => {
    const { state, encode } = tracked([
      ['a', () => Readable.from([Buffer.from('a')])],
      ['b', () => { throw new Error('open refused'); }],
      ['c', () => Readable.from([Buffer.from('c')])],
    ]);
    await expect(encode(new Writable({ write(_, __, done) { done(); } }))).rejects.toThrow('open refused');
    await delay(50);
    expect(state.opened).toEqual(['a', 'b']);
  });

  // Accepts `count` writes (the first is the first local header), then fails.
  const failingAfter = (count, failure = new Error('disk full')) => {
    let writes = 0;
    return new Writable({ write(_, __, done) { writes += 1; done(writes > count ? failure : null); } });
  };

  it('opens no entry once the output has failed', async () => {
    const { state, encode } = tracked([['a', endless], ['b', endless]]);
    await expect(encode(failingAfter(0))).rejects.toThrow('disk full');
    await delay(50);
    expect(state.opened).toEqual([]);
  });

  it('rejects when the output fails, closes the entry being read and opens no other', async () => {
    const { state, encode } = tracked([['a', endless], ['b', endless]]);
    await expect(encode(failingAfter(2))).rejects.toThrow('disk full');
    const [source] = state.streams;
    await closed(source);
    expect(source.destroyed).toBe(true);
    await delay(50);
    expect(state.opened).toEqual(['a']);
    expect(state.errors).toEqual([]);
  });

  it('opens no entry after an output failure while entries keep finishing', async () => {
    const small = () => Readable.from([Buffer.from('small entry')]);
    const { state, encode } = tracked(Array.from({ length: 50 }, (_, i) => [`${i}.jpg`, small]));
    let writes = 0;
    const output = new Writable({
      write(_, __, done) {
        writes += 1;
        setImmediate(() => done(writes > 3 ? new Error('disk full') : null));
      },
    });
    await expect(encode(output)).rejects.toThrow('disk full');
    await delay(100);
    expect(state.afterRejection).toEqual([]);
    expect(state.opened.length).toBeLessThan(50);
    for (const stream of state.streams) {
      await closed(stream);
      expect(stream.destroyed).toBe(true);
    }
    expect(state.errors).toEqual([]);
  });

  // The output fails synchronously on the first entry's data descriptor, the last
  // write of that entry, after which yazl moves straight on to the next entry.
  it('opens no entry after an output failure on a data descriptor', async () => {
    const events = [];
    const small = (name) => () => {
      events.push(`open ${name}`);
      return Readable.from([Buffer.from('small entry')]);
    };
    const { state, encode } = tracked(['a', 'b', 'c'].map((name) => [name, small(name)]));
    const failure = new Error('disk full at the descriptor');
    const output = new Writable({
      write(chunk, _, done) {
        if (chunk.length >= 4 && chunk.readUInt32LE(0) === 0x08074b50) {
          events.push('output failure');
          done(failure);
        } else {
          done();
        }
      },
    });
    expect(await encode(output).catch((err) => err)).toBe(failure);
    await delay(50);
    expect(events).toEqual(['open a', 'output failure']);
    expect(state.opened).toEqual(['a']);
    expect(state.errors).toEqual([]);
  });

  // Destruction that completes only when released: the failure is not reported while
  // the entry stream still holds its resources.
  it('rejects only once the entry being read has finished closing', async () => {
    let release;
    let source;
    const gated = () => {
      source = new Readable({
        read() { this.push(BLOCK); },
        destroy(err, callback) { release = () => callback(err); },
      });
      return source;
    };
    const { state, encode } = tracked([['a', gated], ['b', endless]]);
    const failure = new Error('disk full');
    let outcome = null;
    const settled = encode(failingAfter(2, failure)).then(() => 'resolved', (err) => { outcome = { err, closed: source.closed }; return err; });
    await delay(100);
    expect(outcome).toBe(null);
    expect(source.destroyed).toBe(true);
    expect(source.closed).toBe(false);
    release();
    expect(await settled).toBe(failure);
    expect(outcome.closed).toBe(true);
    expect(state.opened).toEqual(['a']);
    expect(state.errors).toEqual([]);
  });

  it('does not wait for a close that an entry stream never announces', async () => {
    const silent = () => new Readable({ emitClose: false, read() { this.push(BLOCK); } });
    const { state, encode } = tracked([['a', silent], ['b', silent]]);
    await expect(encode(failingAfter(2))).rejects.toThrow('disk full');
    expect(state.streams[0].destroyed).toBe(true);
    expect(state.opened).toEqual(['a']);
  });
});

// Linux only: the adapter's memory is sampled from /proc while its output is
// not being read, which is what a stalled destination does to it.
describe.runIf(process.platform === 'linux')('codec adapter backpressure', () => {
  it('stays bounded in memory while its output is not consumed', async () => {
    const dir = scratch();
    const large = [{ name: 'large.bin', data: randomFillSync(Buffer.allocUnsafe(192 * MIB)) }];
    const file = prepare(dir, large);
    const fd = openSync(file, 'r');
    const child = spawn(process.execPath, [ADAPTER, 'zip_encode', manifestLength(large)], { stdio: [fd, 'pipe', 'pipe'] });
    closeSync(fd);
    const rss = () => Number(/VmRSS:\s+(\d+) kB/.exec(readFileSync(`/proc/${child.pid}/status`, 'utf8'))[1]);
    let received = 0;
    child.stdout.once('data', (chunk) => { received += chunk.length; child.stdout.pause(); });
    await new Promise((resolve) => { setTimeout(resolve, 1500); });
    const stalled = rss();
    const stalledReceived = received;
    child.stdout.on('data', (chunk) => { received += chunk.length; });
    child.stdout.resume();
    const status = await new Promise((resolve) => child.on('close', resolve));
    expect(status).toBe(0);
    // A stalled consumer held the encoder after a small part of the output.
    expect(stalledReceived).toBeLessThan(4 * MIB);
    expect(received).toBeGreaterThan(192 * MIB);
    // Far below the 192 MiB payload: entry bytes are not accumulated.
    expect(stalled).toBeLessThan(160 * 1024);
  }, 120_000);
});

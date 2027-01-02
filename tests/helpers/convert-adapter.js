// Runs `convert_render` and `prompt_edit` of the codec adapter as the native
// worker runs them: one process per image, a private prepared file as standard
// input, the header's length as the expected value, and the facts and the image
// on standard output.
import { spawnSync } from 'node:child_process';
import { closeSync, openSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const CODEC_ADAPTER = fileURLToPath(new URL('../../src/native/codec-adapter.js', import.meta.url));

let prepared = 0;

// Writes the prepared input into `dir` and returns its path and header length.
export function prepareConversion(dir, source, header) {
  const json = Buffer.from(JSON.stringify({ parts: [source.length], ...header }));
  const length = Buffer.alloc(4);
  length.writeUInt32BE(json.length);
  const file = path.join(dir, `convert-input-${prepared++}`);
  writeFileSync(file, Buffer.concat([source, json, length]));
  return { file, headerBytes: json.length };
}

export function convertRender(dir, source, header, given) {
  return rendered('convert_render', dir, source, header, given);
}

export function promptEdit(dir, source, options, given) {
  return rendered('prompt_edit', dir, source, { options }, given);
}

function rendered(operation, dir, source, header, { expected } = {}) {
  const { file, headerBytes } = prepareConversion(dir, source, header);
  const stdin = openSync(file, 'r');
  try {
    const result = spawnSync(process.execPath, [CODEC_ADAPTER, operation, String(expected ?? headerBytes)], {
      stdio: [stdin, 'pipe', 'pipe'], maxBuffer: 512 * 1024 * 1024, cwd: '/', env: {},
    });
    const { status, stdout } = result;
    const stderr = result.stderr.toString('utf8');
    if (status !== 0) return { status, stderr, stdout };
    const image = 4 + stdout.readUInt32BE(0);
    return { status, stderr, facts: JSON.parse(stdout.subarray(4, image).toString('utf8')), image: stdout.subarray(image) };
  } finally {
    closeSync(stdin);
  }
}

// The prompt edit of the codec adapter (`prompt_edit`) writes exactly the image
// the prompt editor makes, and is refused for the same reason. What Core makes
// of it in a project is covered by native-processing-connected.test.js.
import { spawn, spawnSync } from 'node:child_process';
import { closeSync, mkdtempSync, openSync, readdirSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { deflateSync } from 'node:zlib';
import sharp from 'sharp';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createPngChunk, editWorkflowPromptsInPng, normalizePromptEditOptions, parsePngChunks, PNG_SIGNATURE, PNG_TEXT_CHUNK_MAX_DECOMPRESSED_BYTES, PNG_TEXT_CHUNK_MAX_INPUT_BYTES } from '../src/services/workflow-prompt-editor.js';
import { CODEC_ADAPTER, prepareConversion, promptEdit } from './helpers/convert-adapter.js';

const latin = (text) => Buffer.from(text, 'latin1');
const text = (key, value) => createPngChunk('tEXt', Buffer.concat([latin(key), Buffer.from([0]), latin(value)]));
const ztext = (key, value) => createPngChunk('zTXt', Buffer.concat([latin(key), Buffer.from([0, 0]), deflateSync(latin(value))]));
const itext = (key, value, { compressed = false, language = '', translated = '' } = {}) => createPngChunk('iTXt', Buffer.concat([
  latin(key), Buffer.from([0, compressed ? 1 : 0, 0]), latin(language), Buffer.from([0]), Buffer.from(translated, 'utf8'), Buffer.from([0]),
  compressed ? deflateSync(Buffer.from(value, 'utf8')) : Buffer.from(value, 'utf8'),
]));

// An image with `chunks` before its first IDAT.
let plain;
function withChunks(...chunks) {
  const parsed = parsePngChunks(plain);
  const at = parsed.findIndex((chunk) => chunk.type === 'IDAT');
  return Buffer.concat([PNG_SIGNATURE, ...parsed.slice(0, at).map((chunk) => chunk.raw), ...chunks, ...parsed.slice(at).map((chunk) => chunk.raw)]);
}

const sampler = (positive, negative) => ({
  1: { class_type: 'KSampler', inputs: { seed: 7, positive: ['2', 0], negative: ['3', 0] } },
  2: { class_type: 'CLIPTextEncode', inputs: { text: positive } },
  3: { class_type: 'CLIPTextEncode', inputs: { text: negative } },
});
const comfyWorkflow = (positive) => ({
  nodes: [
    { id: 1, type: 'KSampler', inputs: [{ name: 'positive', link: 9 }, { name: 'negative', link: null }] },
    { id: 2, type: 'CLIPTextEncode', widgets_values: [positive] },
  ],
  links: [[9, 2, 0, 1, 0, 'CONDITIONING']],
});
const A1111 = 'a cat, blurry\nNegative prompt: lowres, text\nSteps: 20, Sampler: Euler a, CFG scale: 7, Seed: 1, Size: 512x512, Model: x';

const RULES = {
  positive: { rules: [
    { type: 'append', text: ', ink' }, { type: 'remove', text: ', blurry' }, { type: 'replace', search: 'cat', replacement: 'lynx' },
    { type: 'prepend', text: 'never', enabled: false },
  ] },
  negative: { rules: [{ type: 'prepend', text: 'watermark, ' }] },
};
const UNICODE = { positive: { rules: [{ type: 'append', text: ', 猫 é 🎨' }] }, negative: { rules: [] } };
const NOTHING = { positive: { rules: [{ type: 'remove', text: 'not there' }] }, negative: { rules: [] } };

let dir;
beforeEach(async () => {
  dir = mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-prompt-edit-'));
  const pixels = Buffer.from(Array.from({ length: 9 * 7 * 4 }, (_, at) => (at * 37) % 256));
  plain ??= await sharp(pixels, { raw: { width: 9, height: 7, channels: 4 } }).png().withMetadata({ density: 300 }).toBuffer();
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

// What the worker takes for a prompt edit's rules.
const rulesOf = (options) => normalizePromptEditOptions(options);

const IMAGES = {
  'ComfyUI, tEXt prompt': () => withChunks(text('prompt', JSON.stringify(sampler('a cat, blurry', 'lowres')))),
  'ComfyUI, tEXt prompt and workflow': () => withChunks(
    text('prompt', JSON.stringify(sampler('a cat, blurry', 'lowres'))), text('workflow', JSON.stringify(comfyWorkflow('a cat'))),
  ),
  'ComfyUI, workflow alone, zTXt': () => withChunks(ztext('workflow', JSON.stringify(comfyWorkflow('a cat')))),
  'ComfyUI, iTXt with language and translation': () => withChunks(
    itext('prompt', JSON.stringify(sampler('ein Kater, é, 猫 cat', 'schlecht')), { language: 'de', translated: 'Eingabe é' }),
  ),
  'ComfyUI, compressed iTXt': () => withChunks(itext('prompt', JSON.stringify(sampler('a cat 🎨', 'lowres')), { compressed: true })),
  'ComfyUI under another keyword': () => withChunks(text('Éxtra key', JSON.stringify({ comfyui: sampler('a cat', 'lowres') }))),
  'A1111, tEXt': () => withChunks(text('parameters', A1111)),
  'A1111, zTXt': () => withChunks(ztext('parameters', A1111)),
  'A1111, iTXt': () => withChunks(itext('parameters', A1111.replace('a cat', 'une é cat 猫'))),
  'A1111, upper-case keyword and CRLF': () => withChunks(text('Parameters', A1111.replaceAll('\n', '\r\n'))),
  'many chunks of every kind': () => withChunks(
    text('Software', 'paint'), ztext('Comment', 'x'.repeat(5000)), itext('Author', 'É 猫', { compressed: true }),
    createPngChunk('tIME', Buffer.from([7, 234, 1, 1, 0, 0, 0])), createPngChunk('prVt', Buffer.from([0, 255, 1, 2])),
    text('parameters', A1111), text('prompt', JSON.stringify(sampler('a cat', 'lowres'))), text('prompt', '{"second": true}'),
  ),
  'no prompt at all': () => plain,
  'metadata without a prompt': () => withChunks(text('Comment', 'a cat'), text('parameters', '')),
};

describe('prompt_edit and the prompt editor', () => {
  describe.each(Object.entries(IMAGES))('%s', (name, image) => {
    it.each([['rules of both sides', RULES], ['rules with Unicode', UNICODE], ['rules that change nothing', NOTHING], ['no rules', {}]])(
      'writes the same bytes and tells the same, with %s',
      (_, options) => {
        const source = image();
        const expected = editWorkflowPromptsInPng(source, options);
        const result = promptEdit(dir, source, rulesOf(options));
        expect(result.stderr).toBe('');
        expect(result.facts).toEqual({
          changed: expected.changed,
          metadata_key: expected.metadataKey,
          positive_changed: expected.positiveChanged,
          negative_changed: expected.negativeChanged,
          width: 9,
          height: 7,
          byte_size: expected.changed ? expected.buffer.length : 0,
        });
        expect(result.image.equals(expected.changed ? expected.buffer : Buffer.alloc(0))).toBe(true);
      },
    );
  });

  it('edits every kind of image with a prompt, and only those', () => {
    const edited = Object.entries(IMAGES).filter(([, image]) => promptEdit(dir, image(), rulesOf(RULES)).facts.changed).map(([name]) => name);
    expect(edited).toEqual(Object.keys(IMAGES).slice(0, 11));
  });

  it('keeps every chunk but the edited one, and the pixels', async () => {
    const source = IMAGES['many chunks of every kind']();
    const { image } = promptEdit(dir, source, rulesOf(RULES));
    const [before, after] = [source, image].map((png) => parsePngChunks(png).map((chunk) => chunk.raw.toString('hex')));
    expect(after.length).toBe(before.length);
    const changed = before.flatMap((chunk, at) => (chunk === after[at] ? [] : [Buffer.from(after[at], 'hex').toString('latin1', 4, 14)]));
    expect(changed).toEqual(['tEXtprompt']);
    const pixels = (png) => sharp(png).raw().toBuffer();
    expect((await pixels(image)).equals(await pixels(source))).toBe(true);
  });

  const corrupted = () => {
    const png = IMAGES['ComfyUI, tEXt prompt']();
    png[png.indexOf('KSampler') + 1] ^= 1;
    return png;
  };
  it.each([
    ['not a PNG', () => Buffer.from('GIF89a, and nothing else'), 'INVALID_PNG_SIGNATURE'],
    ['empty', () => Buffer.alloc(0), 'INVALID_PNG_SIGNATURE'],
    ['a wrong CRC', corrupted, 'INVALID_PNG_CRC'],
    ['cut short', () => IMAGES['A1111, tEXt']().subarray(0, 120), 'MALFORMED_PNG'],
    ['bytes after its end', () => Buffer.concat([plain, Buffer.from('more')]), 'MALFORMED_PNG'],
    ['compressed text that cannot be inflated', () => withChunks(createPngChunk('zTXt', latin('prompt\0\0no deflate data'))), 'MALFORMED_PNG_METADATA'],
    ['a compression it does not know', () => withChunks(createPngChunk('zTXt', latin('prompt\0\x01x'))), 'MALFORMED_PNG'],
    ['metadata that inflates beyond the bound', () => withChunks(ztext('prompt', 'x'.repeat(PNG_TEXT_CHUNK_MAX_DECOMPRESSED_BYTES + 1))), 'OVERSIZED_PNG_METADATA'],
    ['a longer chunk than it reads', () => withChunks(text('prompt', 'x'.repeat(PNG_TEXT_CHUNK_MAX_INPUT_BYTES))), 'OVERSIZED_PNG_METADATA'],
  ])('refuses %s with the code of the outgoing editor', (_, image, code) => {
    const source = image();
    let refusal;
    try {
      editWorkflowPromptsInPng(source, RULES);
    } catch (err) {
      refusal = err;
    }
    expect(refusal?.code).toBe(code);
    const result = promptEdit(dir, source, rulesOf(RULES));
    expect([result.status, result.stdout.length]).toEqual([1, 0]);
    expect(result.stderr.startsWith(`codec-adapter prompt_edit: ${code}: ${refusal.message}`)).toBe(true);
    expect(result.stderr.length).toBeLessThan(300);
  });

  it('refuses rules that are none, and a header of another length', () => {
    const source = IMAGES['A1111, tEXt']();
    const invalid = promptEdit(dir, source, { positive: [{ type: 'strip', text: 'x' }], negative: [] });
    expect([invalid.status, invalid.stderr]).toEqual([1, 'codec-adapter prompt_edit: INVALID_PROMPT_RULE: positive.rules[0] has an unsupported type.\n']);
    const other = promptEdit(dir, source, rulesOf(RULES), { expected: 7 });
    expect([other.status, other.stdout.length]).toEqual([1, 0]);
    expect(other.stderr).toContain('is not the expected 7');
    const unnamed = spawnSync(process.execPath, [CODEC_ADAPTER, 'prompt_edit'], { encoding: 'utf8', env: {} });
    expect([unnamed.status, unnamed.stdout]).toEqual([2, '']);
  });

  it('is killed with nothing left but its input', async () => {
    const before = readdirSync(dir);
    const { file, headerBytes } = prepareConversion(dir, withChunks(text('prompt', JSON.stringify(sampler('x'.repeat(2_000_000), '')))), { options: rulesOf(RULES) });
    const stdin = openSync(file, 'r');
    // Nobody reads its output, so that it is still writing as it is killed.
    const child = spawn(process.execPath, [CODEC_ADAPTER, 'prompt_edit', String(headerBytes)], { stdio: [stdin, 'pipe', 'ignore'], cwd: dir, env: {} });
    closeSync(stdin);
    await new Promise((resolve) => { child.stdout.once('readable', resolve); });
    child.kill('SIGKILL');
    const signal = await new Promise((resolve) => { child.once('exit', (_, by) => resolve(by)); child.stdout.resume(); });
    expect(signal).toBe('SIGKILL');
    expect(readdirSync(dir)).toEqual([...before, path.basename(file)]);
  });
});

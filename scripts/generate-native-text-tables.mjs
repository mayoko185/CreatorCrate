/**
 * Generates native/creatorcrate-native/src/text/tables.rs: the character data
 * with which CreatorCrate Core derives a Project option's value and compares
 * its name exactly as `slugify` (@sindresorhus/slugify) and
 * `localeCompare(..., 'en-US', { sensitivity: 'accent' })` do.
 *
 *   node scripts/generate-native-text-tables.mjs          writes the file
 *   node scripts/generate-native-text-tables.mjs --check  fails if it differs
 *
 * The data are taken from the runtime (`String.prototype.normalize`, Unicode
 * properties and ICU's collation) and from the installed transliteration
 * package. They are data of one Unicode version: regenerating with another
 * Node.js version can change them.
 */
import { readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const target = path.join(root, 'native/creatorcrate-native/src/text/tables.rs');
const slugifyPath = createRequire(path.join(root, 'package.json')).resolve('@sindresorhus/slugify');
const packaged = createRequire(slugifyPath);
const load = async (file) => (await import(pathToFileURL(file).href)).default;
const transliteratePath = packaged.resolve('@sindresorhus/transliterate');
const replacements = new Map([
  ...await load(path.join(path.dirname(transliteratePath), 'replacements.js')),
  ...await load(path.join(path.dirname(slugifyPath), 'overridable-replacements.js')),
]);

const collator = new Intl.Collator('en-US', { sensitivity: 'accent' });
const same = (a, b) => collator.compare(a, b) === 0;
const points = (text) => [...text].map((c) => c.codePointAt(0));

// Every assigned character but surrogates, private use and those that
// decompose to nothing else and equal nothing else: Han ideographs and Hangul
// syllables (whose decomposition is arithmetic).
const characters = [];
for (let cp = 1; cp <= 0xe01ff; cp += 1) {
  if ((cp >= 0x3400 && cp <= 0x9fff) || (cp >= 0xac00 && cp <= 0xf8ff) || (cp >= 0x20000 && cp <= 0x2f7ff)
    || (cp >= 0x2fa20 && cp < 0xe0000)) continue;
  const c = String.fromCodePoint(cp);
  if (!/\p{Cn}/u.test(c)) characters.push(c);
}

// Marks by their order within a combining sequence. Only the order matters, so
// each gets the rank of its combining class among those there are.
const LOWEST = '\u0334';
const HIGH = '\u0301';
const isMark = (c) => c === LOWEST || `x${c}${LOWEST}`.normalize('NFD') === `x${LOWEST}${c}`
  || `x${HIGH}${c}`.normalize('NFD') === `x${c}${HIGH}` || c === HIGH;
const before = (a, b) => a !== b && `x${b}${a}`.normalize('NFD') === `x${a}${b}`;
const marks = characters.filter((c) => c.normalize('NFD') === c && isMark(c));
const classes = [];
for (const mark of marks) {
  if (!classes.some((known) => !before(mark, known) && !before(known, mark))) classes.push(mark);
}
classes.sort((a, b) => (before(a, b) ? -1 : 1));
const rankOf = (mark) => 1 + classes.findIndex((known) => !before(mark, known) && !before(known, mark));

const decompositions = [];
const compositions = [];
for (const c of characters) {
  const canonical = c.normalize('NFD');
  const compatible = c.normalize('NFKD');
  if (compatible !== c) decompositions.push([c, canonical !== c ? canonical : null, compatible]);
  if (canonical !== c && c.normalize('NFC') === c) {
    const parts = [...canonical];
    const last = parts.pop();
    const first = parts.join('').normalize('NFC');
    if ([...first].length !== 1 || (first + last).normalize('NFC') !== c) throw new Error(`no pair composes U+${points(c)[0].toString(16)}`);
    compositions.push([first, last, c]);
  }
}
compositions.sort((a, b) => points(a[0])[0] - points(b[0])[0] || points(a[1])[0] - points(b[1])[0]);

// Each key is replaced everywhere before the next is looked for, so a
// replacement holding a later key is replaced again, and a sequence whose
// first character has an earlier key of its own is never found.
const applied = (text) => [...replacements].reduce((result, [key, value]) => result.replaceAll(key, value), text);
const replaced = [];
const sequences = [];
for (const key of replacements.keys()) {
  const [first, ...rest] = key;
  if (key.normalize('NFC') !== key) continue; // never in the normalized text
  if (rest.length === 0) replaced.push([key, applied(key)]);
  else if (applied(key) !== [first, ...rest].map(applied).join('')) sequences.push([key, applied(key)]);
}
replaced.sort((a, b) => points(a[0])[0] - points(b[0])[0]);
sequences.sort((a, b) => points(a[0])[0] - points(b[0])[0]);

// What the label comparison compares: a character's compatibility
// decomposition in lower case, without what the collation ignores, each
// remaining character by the first of those equal to it. Where that is not
// what the collation says, the character stands for itself.
const ignorable = characters.filter((c) => same(c, ''));
const ignored = new Set(ignorable);
const fold = (text) => text.normalize('NFKD').toLowerCase().normalize('NFKD');
const own = [];
const atoms = new Set();
for (const c of characters) {
  if (ignored.has(c)) continue;
  const key = fold(c);
  if (same(c, key)) for (const atom of key) atoms.add(atom);
  else if (c.normalize('NFD') === c) { own.push(c); atoms.add(c); }
}
const sorted = [...atoms].filter((atom) => !ignored.has(atom)).sort(collator.compare);
// A character may equal a pair of letters without decomposing to it.
const letters = [...'abcdefghijklmnopqrstuvwxyz'];
const pairs = letters.flatMap((a) => letters.map((b) => a + b));
const equal = [];
for (let start = 0; start < sorted.length;) {
  let end = start + 1;
  while (end < sorted.length && same(sorted[start], sorted[end])) end += 1;
  const group = sorted.slice(start, end).sort((a, b) => points(a)[0] - points(b)[0]);
  const pair = letters.includes(group[0]) || !group.some((member) => /\p{Script=Latin}/u.test(member))
    ? undefined : pairs.find((candidate) => same(group[0], candidate));
  for (const member of group) if (pair !== undefined || member !== group[0]) equal.push([member, pair ?? group[0]]);
  start = end;
}
// Nor need it be a letter: a circled number equals another that decomposes to
// its digits. What decomposes to nothing is then compared by what does.
const equals = new Map(equal);
const ownSet = new Set(own);
const keyOf = (c) => (ownSet.has(c) ? [c] : [...fold(c)]).filter((atom) => !ignored.has(atom)).map((atom) => equals.get(atom) ?? atom).join('');
const han = Array.from({ length: 0x9fff - 0x3400 + 1 }, (_, index) => String.fromCodePoint(0x3400 + index));
const compared = [...characters.filter((c) => !ignored.has(c)), ...han].sort(collator.compare);
for (let start = 0; start < compared.length;) {
  let end = start + 1;
  while (end < compared.length && same(compared[start], compared[end])) end += 1;
  const group = compared.slice(start, end);
  if (new Set(group.map(keyOf)).size > 1) {
    const key = keyOf(group.find((c) => !ownSet.has(c) && fold(c) !== c && fold(c) !== c.toLowerCase()) ?? group[0]);
    for (const c of group) if (keyOf(c) !== key && same(c, key) && (ownSet.has(c) || fold(c) === c)) equals.set(c, key);
  }
  start = end;
}
equal.splice(0, equal.length, ...equals);
equal.sort((a, b) => points(a[0])[0] - points(b[0])[0]);

const byCodePoint = (list) => [...list].sort((a, b) => points(a)[0] - points(b)[0]);
function ranges(list, valueOf = () => null) {
  const out = [];
  for (const c of byCodePoint(list)) {
    const cp = points(c)[0];
    const value = valueOf(c);
    const last = out.at(-1);
    if (last && last[1] === cp - 1 && last[2] === value) last[1] = cp;
    else out.push([cp, cp, value]);
  }
  return out;
}

const escaped = (c) => {
  const cp = points(c)[0];
  return cp > 0x20 && cp < 0x7f && c !== '"' && c !== '\\' && c !== "'" ? c : `\\u{${cp.toString(16)}}`;
};
const character = (c) => `'${escaped(c)}'`;
const string = (text) => `"${[...text].map(escaped).join('')}"`;
const point = (cp) => character(String.fromCodePoint(cp));

function table(name, type, doc, items) {
  const lines = [];
  let line = '   ';
  for (const item of items) {
    if (line.length + item.length + 2 > 118) { lines.push(line); line = '   '; }
    line += ` ${item},`;
  }
  if (line.trim() !== '') lines.push(line);
  return `${doc.map((text) => `/// ${text}\n`).join('')}pub static ${name}: [${type}; ${items.length}] = [\n${lines.join('\n')}\n];\n`;
}

const diacritics = characters.filter((c) => /\p{Diacritic}/u.test(c));
const output = [
  '//! Character data of [`super`], generated by scripts/generate-native-text-tables.mjs\n'
  + `//! from Unicode ${process.versions.unicode}, ICU ${process.versions.icu} and the installed transliteration package. Not edited by hand.\n`,
  '#[rustfmt::skip]\n' + table('DECOMPOSITIONS', '(char, bool, &str)', [
    'Every character that decomposes but the Hangul syllables: whether canonically,',
    'then its full decomposition, the compatible one where they differ.',
  ], decompositions.map(([c, canonical, compatible]) => {
    if (canonical !== null && canonical !== compatible && canonical.normalize('NFKD') !== compatible) throw new Error('unexpected');
    return `(${character(c)}, ${canonical !== null}, ${string(canonical ?? compatible)})`;
  })),
  '#[rustfmt::skip]\n' + table('COMPOSITIONS', '(char, char, char)', ['The canonical compositions: first, second, composed.'],
    compositions.map((entry) => `(${entry.map(character).join(', ')})`)),
  '#[rustfmt::skip]\n' + table('MARKS', '(char, char, u8)', [
    'Combining marks, from and to, with the rank of their combining class.',
  ], ranges(marks, rankOf).map(([from, to, rank]) => `(${point(from)}, ${point(to)}, ${rank})`)),
  '#[rustfmt::skip]\n' + table('DIACRITICS', '(char, char)', ['Characters with the property Diacritic, from and to.'],
    ranges(diacritics).map(([from, to]) => `(${point(from)}, ${point(to)})`)),
  '#[rustfmt::skip]\n' + table('REPLACEMENTS', '(char, &str)', ['What a value writes for a character of its name.'],
    replaced.map(([key, value]) => `(${character(key)}, ${string(value)})`)),
  '#[rustfmt::skip]\n' + table('SEQUENCES', '(&str, &str)', ['What a value writes for characters of its name that follow each other.'],
    sequences.map(([key, value]) => `(${string(key)}, ${string(value)})`)),
  '#[rustfmt::skip]\n' + table('IGNORED', '(char, char)', ['Characters a comparison of names ignores, from and to.'],
    ranges(ignorable).map(([from, to]) => `(${point(from)}, ${point(to)})`)),
  '#[rustfmt::skip]\n' + table('OWN', 'char', ['Characters a comparison of names takes as they are, not by their decomposition.'],
    byCodePoint(own).map(character)),
  '#[rustfmt::skip]\n' + table('EQUAL', '(char, &str)', ['Characters a comparison of names takes for others.'],
    equal.map(([member, first]) => `(${character(member)}, ${string(first)})`)),
].join('\n');

const summary = {
  decompositions: decompositions.length, compositions: compositions.length, marks: marks.length, classes: classes.length,
  replacements: replaced.length, sequences: sequences.length, ignorable: ignorable.length, own: own.length, equal: equal.length, bytes: output.length,
};
if (process.argv.includes('--check')) {
  const matches = readFileSync(target, 'utf8').replaceAll('\r\n', '\n') === output;
  console.log(matches ? 'the generated tables are current' : 'the generated tables differ', JSON.stringify(summary));
  process.exitCode = matches ? 0 : 1;
} else {
  writeFileSync(target, output);
  console.log(JSON.stringify(summary));
}

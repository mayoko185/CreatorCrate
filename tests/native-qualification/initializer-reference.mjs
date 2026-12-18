// Node.js reference for the native database initializer's differential
// qualification (persistence::initialize). From the repository root:
//
//   node tests/native-qualification/initializer-reference.mjs generate <dir>
//   node tests/native-qualification/initializer-reference.mjs verify <dir>
//
// `generate` writes into the new directory <dir>, using only the application's
// own database code (src/db.js: openDatabase, runMigrations and the SQL
// functions they register) and the real migrations:
//   functions.json  SQL expressions over both application SQL functions with
//                   the type and hex of the value better-sqlite3 returns;
//   lower.txt       per code point: JavaScript's lowercase where it differs,
//                   and the Final_Sigma behavior around it (see lowerLine);
//   order.json      pairwise localeCompare signs of generated filenames, and
//                   the order in which runMigrations actually applied a
//                   directory of synthetic migrations;
//   databases/      a fresh database, historical fixtures cut at the rebuild
//                   migration 028, at 034, 049 and 060 with representative
//                   records, each fixture upgraded by the application, an
//                   invalid-catalogue fixture, and node.json describing the
//                   application's failure and retry dispositions.
// The native test (`--ignored differential`) reads it through
// CREATORCRATE_INIT_REFERENCE and writes native-*.db back into <dir>.
// `verify` then opens each native-*.db with the application's openDatabase
// and runMigrations and checks that nothing is pending and the database is
// intact. Output stays within <dir>; the printed summary is bounded.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const { openDatabase, runMigrations, closeDatabase } = await import(pathToFileURL(path.join(root, 'src/db.js')).href);
const MIGRATIONS = path.join(root, 'migrations');
const migrationNames = fs.readdirSync(MIGRATIONS).filter((n) => n.endsWith('.sql')).sort();

const [, , mode, outArg] = process.argv;
if (!['generate', 'verify'].includes(mode) || !outArg) {
  console.error('usage: initializer-reference.mjs generate|verify <dir>');
  process.exit(2);
}
const out = path.resolve(outArg);
const summary = [];

function functionDatabase(scratch) {
  // runMigrations registers the catalogue validator; an empty migration
  // directory applies nothing.
  const empty = path.join(scratch, 'empty-migrations');
  fs.mkdirSync(empty, { recursive: true });
  const db = openDatabase(':memory:');
  runMigrations(db, empty);
  return db;
}

const hex = (s) => Buffer.from(s, 'utf8').toString('hex').toUpperCase();
const textExpr = (s) => `CAST(X'${hex(s)}' AS TEXT)`;

function functionCases() {
  const lower = [
    'NULL', "''", textExpr('ASCII Mixed Case 123'), textExpr('ÀÉÎÕÜ àéîõü'), textExpr('K'),
    textExpr('İstanbul'), textExpr('ΟΔΟΣ'), textExpr('ΟΔΟΣ ΣΑ Σ'), textExpr('Σ'), textExpr('AΣ.'),
    textExpr('AͅΣ'), textExpr('ǅ ǈ Ǌ'), textExpr('ẞ ß'), textExpr('Ⅻ ⓐ Ⓐ'), textExpr('𐐀𐐁 𞤀'),
    textExpr('ＡＢＣ'), textExpr('IMG_0001.JPG'), textExpr('Photo.JPEG'), textExpr('İ̇'),
    "CAST(X'C3' AS TEXT)", "CAST(X'EDA080' AS TEXT)", "CAST(X'F09F98' AS TEXT)",
    "CAST(X'C0AF' AS TEXT)", "CAST(X'FF41' AS TEXT)", "CAST(X'E282AC41E2' AS TEXT)",
    "X''", "X'41C3A9'", "X'C3'", "X'00410042'", "X'F4908080'",
    '0', '1', '-1', '42', '9007199254740993', '9223372036854775807', '-9223372036854775808',
    '1000000000000000000000', '0.0', '-0.0', '1.5', '-2.25', '0.1', '1e21', '1e-7', '0.000001',
    '123456789012345680000', '1.7976931348623157e308', '5e-324', '2.2250738585072014e-308',
    '9e999', '-9e999', '100.0', '1e20', '1.0e-6', '3.14159', '0.30000000000000004',
  ];
  // Deterministic doubles from bit patterns, and integers around 2^53.
  let state = 0x2545f4914f6cdd1dn;
  const next = () => {
    state ^= (state << 13n) & 0xffffffffffffffffn;
    state ^= state >> 7n;
    state ^= (state << 17n) & 0xffffffffffffffffn;
    return state & 0xffffffffffffffffn;
  };
  const view = new DataView(new ArrayBuffer(8));
  for (let i = 0; i < 400; i++) {
    view.setBigUint64(0, next());
    const x = view.getFloat64(0);
    if (Number.isFinite(x)) lower.push(realLiteral(x));
  }
  for (let i = 0; i < 100; i++) {
    const n = (next() >> 1n) * (i % 2 ? 1n : -1n);
    lower.push(n.toString());
  }
  const catalogue = catalogueDocuments();
  return { lower, catalogue };
}

// A REAL literal for x: JavaScript's shortest round-trip form. Both runtimes
// evaluate the same literal, so any difference in how their SQLite versions
// parse it would show as a mismatch too.
function realLiteral(x) {
  const s = String(x);
  return /[.e]/.test(s) ? s : `${s}.0`;
}

function catalogueDocuments() {
  const entry = (value, label, color = '#AAAAAA') => ({ value, label, color });
  const doc = (entries, extra = {}) => JSON.stringify({ version: 1, entries, ...extra });
  const base = [entry('tbd', 'Tbd'), entry('planned', 'Planned'), entry('in-progress', 'In Progress', '#22D3EE')];
  const docs = [
    doc(base), doc([]), doc(base, { extra: { nested: [1, 2, { a: null }] } }), '{"entries":[],"version":1}',
    '{"version":1.0,"entries":[]}', '{"version":1e0,"entries":[]}', '{"version":10e-1,"entries":[]}',
    '{"version":1.0000000000000001,"entries":[]}', '{"version":"1","entries":[]}', '{"version":2,"entries":[]}',
    '{"version":true,"entries":[]}', '{"version":1,"entries":{}}', '{"version":1}', '{"entries":[]}', '[]', '1', '"x"',
    'null', 'true', '', ' ', '{', '{"version":1,"entries":[],}', '{"version":1,"entries":[1]}',
    '{"version":1,"entries":[null]}', '{"version":1,"entries":[[]]}', ' \t\r\n{"version":1,"entries":[]}\n ',
    '{"version":1,"entries":[]} x', ' {"version":1,"entries":[]}', '{"version":1,"entries":[]} ',
    '{"version":1,"version":2,"entries":[]}', '{"version":2,"version":1,"entries":[]}',
    '{"version":1,"entries":[],"entries":[{"value":"a","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAAA","color":"#BBBBBB"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAAA","x":1}]}',
    '{"version":1,"entries":[{"value":"a","label":"A"}]}', '{"__proto__":{"version":1},"entries":[]}',
    '{"version":1,"entries":[],"__proto__":null}',
    '{"version":1,"entries":[{"value":"a","label":"A","__proto__":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":["#AAAAAA"]}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":[["#AAAAAA"]]}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":["#AAAAAA","#BBBBBB"]}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":[]}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":[null]}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":{"toString":"#AAAAAA"}}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":123456}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":null}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#aaaaaa"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAAG"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAAA\\n"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"\\u0023AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"all","label":"All","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"ALL","label":"All","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a-","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"-a","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a--b","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a-b-9","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a_b","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a\\n","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"é","label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":1,"label":"A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":1,"color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":" A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A ","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A B","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"\\u00a0A","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\\ufeff","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\\u0085","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\\u180e","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"\\u200bA","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\\u3000","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"\\ud800","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"\\ud83d\\ude00","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A","color":"#AAAAAA"},{"value":"a","label":"B","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"Ab","color":"#AAAAAA"},{"value":"b","label":"aB","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"Straße","color":"#AAAAAA"},{"value":"b","label":"STRASSE","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"İ","color":"#AAAAAA"},{"value":"b","label":"i\\u0307","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"İ","color":"#AAAAAA"},{"value":"b","label":"i","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"K","color":"#AAAAAA"},{"value":"b","label":"k","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"ΟΔΟΣ","color":"#AAAAAA"},{"value":"b","label":"οδος","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"ΟΔΟΣ","color":"#AAAAAA"},{"value":"b","label":"οδοσ","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"\\ud800Σ","color":"#AAAAAA"},{"value":"b","label":"\\ud800σ","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"AΣ\\ud800","color":"#AAAAAA"},{"value":"b","label":"aς\\ud800","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"Ǆ","color":"#AAAAAA"},{"value":"b","label":"ǅ","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"Ꭰ","color":"#AAAAAA"},{"value":"b","label":"ꭰ","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"\\u0041","color":"#AAAAAA"},{"value":"b","label":"a","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\\/B","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\\x41","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\u0001","color":"#AAAAAA"}]}',
    '{"version":1,"entries":[{"value":"a","label":"A\u007f","color":"#AAAAAA"}]}',
    "{'version':1,'entries':[]}", '{"version":01,"entries":[]}', '{"version":+1,"entries":[]}',
    '{"version":1.,"entries":[]}', '{"version":.1,"entries":[]}', '{"version":-0,"entries":[]}',
    '{"version":1,"entries":[],"x":1e400}', '{"version":1,"entries":[],"x":-1e400}', '{"version":1e400,"entries":[]}',
    '{"version":1,"entries":[],"x":NaN}', '{"version":1,"entries":[],"x":tru}', '{"version":1,"entries":[]}{}',
    '{"version":1,"entries":[],"x":"\\uZZZZ"}', '{"version":1,"entries":[],"x":"\\u12"}',
    '{"version":1,"entries":[],"x":"' + '\t' + '"}', '{"version":1,"entries":[],"x":"\\a"}',
    '{"version":1 , "entries" : [ ] }',
    `{"version":1,"entries":[],"deep":${'['.repeat(20000)}${']'.repeat(20000)}}`,
    `{"version":1,"entries":[],"deep":${'{"a":'.repeat(5000)}1${'}'.repeat(5000)}}`,
    `{"version":1,"entries":[{"value":"a","label":"${'x'.repeat(100)}","color":"#AAAAAA"}]}`,
    `{"version":1,"entries":[{"value":"a","label":"${'x'.repeat(101)}","color":"#AAAAAA"}]}`,
    `{"version":1,"entries":[{"value":"a","label":"${'😀'.repeat(50)}","color":"#AAAAAA"}]}`,
    `{"version":1,"entries":[{"value":"a","label":"${'😀'.repeat(50)}x","color":"#AAAAAA"}]}`,
    `{"version":1,"entries":[{"value":"a","label":"${'é'.repeat(100)}","color":"#AAAAAA"}]}`,
    `{"version":1,"entries":[{"value":"a","label":"A","color":${'['.repeat(100)}"#AAAAAA"${']'.repeat(100)}}]}`,
    doc(Array.from({ length: 300 }, (_, i) => entry(`v${i}`, `Label ${i}`))),
    doc([...base, entry('archived', 'Archived', '#888888')]),
  ];
  const cases = docs.map((d) => `is_project_option_catalogue_v1_valid(${textExpr(d)})`);
  cases.push(
    'is_project_option_catalogue_v1_valid(NULL)', 'is_project_option_catalogue_v1_valid(1)',
    'is_project_option_catalogue_v1_valid(1.0)', `is_project_option_catalogue_v1_valid(X'${hex(doc(base))}')`,
    "is_project_option_catalogue_v1_valid(CAST(X'7B2276657273696F6E223A312C22656E7472696573223A5B5D7DC3' AS TEXT))",
    "is_project_option_catalogue_v1_valid(CAST(X'7B2276657273696F6E223A312C22656E7472696573223A5B7B2276616C7565223A2261222C226C6162656C223A22C3222C22636F6C6F72223A2223414141414141227D5D7D' AS TEXT))",
  );
  return cases;
}

// For one code point c: JavaScript's lowercase of c where it differs, and
// four Final_Sigma probes (1 where capital sigma became final sigma):
// "A"+c+"Σ", c+"Σ", "AΣ"+c, "AΣ"+c+"A". Only lines that differ from an
// unchanged code point that is neither cased nor case-ignorable ("0011")
// are written.
function lowerLine(cp) {
  const c = String.fromCodePoint(cp);
  const finalAt = (s, i) => (s.toLowerCase()[i < 0 ? s.toLowerCase().length + i : i] === 'ς' ? '1' : '0');
  const bits = finalAt(`A${c}Σ`, -1) + finalAt(`${c}Σ`, -1) + finalAt(`AΣ${c}`, 1) + finalAt(`AΣ${c}A`, 1);
  const lower = c.toLowerCase();
  const locale = c.toLocaleLowerCase('en-US');
  if (locale !== lower) throw new Error(`toLocaleLowerCase('en-US') differs at ${cp.toString(16)}`);
  if (bits === '0011' && lower === c) return null;
  const units = [...lower].map((ch) => ch.codePointAt(0).toString(16)).join(' ');
  return `${cp.toString(16)} ${bits}${lower === c ? '' : ` ${units}`}`;
}

function orderNames() {
  const alphabet = ['a', 'B', '0', '1', '9', '_', '-', '.', ' '];
  const names = [];
  const extend = (prefix, depth) => {
    if (prefix) names.push(prefix);
    if (depth === 0) return;
    for (const ch of alphabet) extend(prefix + ch, depth - 1);
  };
  extend('', 3);
  return [...names, ...migrationNames, '10_b.sql', '9_b.sql', '0100.sql', '99.sql', 'a10b.sql', 'a9b.sql'];
}

function generate() {
  fs.mkdirSync(out, { recursive: false });
  const scratch = path.join(out, 'scratch');
  fs.mkdirSync(scratch);

  const db = functionDatabase(scratch);
  const { lower, catalogue } = functionCases();
  const evaluate = (expr) => {
    try {
      const row = db.prepare(`SELECT typeof(${expr}) t, hex(${expr}) h`).get();
      return { expr, type: row.t, hex: row.h };
    } catch (err) {
      return { expr, error: String(err.message).slice(0, 200) };
    }
  };
  const functions = { lower: lower.map(evaluate), catalogue: catalogue.map(evaluate) };
  closeDatabase(db);
  fs.writeFileSync(path.join(out, 'functions.json'), JSON.stringify(functions));
  summary.push(`functions: ${functions.lower.length} cc_js_lower, ${functions.catalogue.length} validator cases; `
    + `validator true ${functions.catalogue.filter((c) => c.hex === '312E30').length}`);

  const lines = [];
  for (let cp = 0; cp <= 0x10ffff; cp++) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const line = lowerLine(cp);
    if (line) lines.push(line);
  }
  fs.writeFileSync(path.join(out, 'lower.txt'), `${lines.join('\n')}\n`);
  summary.push(`lower: ${lines.length} non-default code points; unicode ${process.versions.unicode} icu ${process.versions.icu}`);

  const names = orderNames();
  let signs = '';
  for (let i = 0; i < names.length; i++) {
    for (let j = i + 1; j < names.length; j++) {
      const s = names[i].localeCompare(names[j], undefined, { numeric: true, sensitivity: 'base' });
      signs += s < 0 ? '-' : s > 0 ? '+' : '0';
    }
  }
  const runDir = path.join(scratch, 'order-run');
  fs.mkdirSync(runDir);
  const runNames = ['10_a.sql', '9_a.sql', '001_x.sql', 'a.sql', 'a_b.sql', 'a-b.sql', 'a.b.sql', 'ab.sql', 'a b.sql',
    'B.sql', 'c10.sql', 'c9.sql', 'c9-z.sql', ...migrationNames.slice(0, 5)];
  fs.writeFileSync(path.join(runDir, 'zz-not-a-migration.txt'), 'ignored');
  for (const name of runNames) {
    fs.writeFileSync(path.join(runDir, name), `INSERT INTO applied_order (name) VALUES ('${name}');`);
  }
  const runDb = openDatabase(':memory:');
  runDb.exec('CREATE TABLE applied_order (seq INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL)');
  runMigrations(runDb, runDir);
  const applied = runDb.prepare('SELECT name FROM applied_order ORDER BY seq').pluck().all();
  closeDatabase(runDb);
  fs.writeFileSync(path.join(out, 'order.json'), JSON.stringify({ names, signs, runNames, applied }));
  summary.push(`order: ${names.length} names, ${signs.length} pairs (${(signs.match(/0/g) || []).length} equal); run applied ${applied.length}`);

  generateDatabases(scratch);
  fs.rmSync(scratch, { recursive: true, force: true });
}

const partial = (scratch, n, replace = {}, label = 'copy') => {
  const dir = path.join(scratch, `migrations-${n}-${label}`);
  fs.mkdirSync(dir);
  for (const name of migrationNames.slice(0, n)) {
    const sql = fs.readFileSync(path.join(MIGRATIONS, name), 'utf8');
    fs.writeFileSync(path.join(dir, name), replace[name] ?? sql);
  }
  return dir;
};

const CATALOGUE_033 = '{"version":1,"entries":[{"value":"tbd","label":"Tbd","color":"#AAAAAA"},'
  + '{"value":"archived","label":"Archived","color":"#888888"},{"value":"custom-x","label":"Custom Ä","color":"#123ABC"},'
  + '{"value":"in-progress","label":"In Progress","color":"#22D3EE"}],"extra":{"k":[1,2.50,"Σ"]}}';
const INVALID_033 = '{"version":1,"entries":[{"value":"tbd","label":"Tbd","color":"#AAAAAA"},'
  + '{"value":"tbd2","label":"TBD","color":"#AAAAAA"}]}';

const FIXTURE_RECORDS = {
  27: `
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at, project_dir)
      VALUES (50, 'Gone', 'gone', 'tbd', 'images', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', 'gone');
    DELETE FROM projects WHERE id = 50;
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at, project_dir)
      VALUES (7, 'Ä Project', 'a-project', 'in-progress', 'comic', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z', 'a-project');
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at, archived_at)
      VALUES (8, 'Old', 'old', 'archived', 'images', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z', '2020-01-03T00:00:00Z');
    INSERT INTO assets (id, project_id, relative_path, filename, extension, created_at, updated_at)
      VALUES (11, 7, 'images/Ä.PNG', 'Ä.PNG', 'PNG', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');
    INSERT INTO releases (id, project_id, title, created_at, updated_at)
      VALUES (3, 7, 'Release Σ', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');
    INSERT INTO release_assets (release_id, asset_id, role, sort_order, created_at)
      VALUES (3, 11, 'source', 0, '2020-01-03T00:00:00Z');`,
  33: `
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
      VALUES (90, 'Gone', 'gone', 'tbd', 'images', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');
    DELETE FROM projects WHERE id = 90;
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
      VALUES (7, 'Custom', 'custom', 'custom-x', 'images', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z');
    UPDATE app_meta SET value = '${CATALOGUE_033}' WHERE key = 'project_options.status_catalogue';`,
  48: `
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
      VALUES (7, 'Before generation', 'before', 'tbd', 'images', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z');`,
  59: `
    INSERT INTO projects (id, title, slug, status, project_type, created_at, updated_at)
      VALUES (7, 'Before 060', 'before', 'tbd', 'images', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z');`,
};

function markers(file) {
  const db = openDatabase(file);
  const rows = db.prepare('SELECT filename, applied_at FROM schema_migrations ORDER BY filename').all();
  closeDatabase(db);
  return rows;
}

function generateDatabases(scratch) {
  const dbs = path.join(out, 'databases');
  fs.mkdirSync(dbs);
  const node = { fixtures: {} };

  const fresh = path.join(dbs, 'fresh.db');
  let db = openDatabase(fresh);
  runMigrations(db, MIGRATIONS);
  closeDatabase(db);
  node.fresh = { markers: markers(fresh).length };

  for (const [n, sql] of Object.entries(FIXTURE_RECORDS)) {
    const fixture = path.join(dbs, `hist-${n.padStart(3, '0')}.db`);
    db = openDatabase(fixture);
    runMigrations(db, partial(scratch, Number(n)));
    db.exec(sql);
    // Fixed historical marker times, so their preservation is observable.
    db.prepare("UPDATE schema_migrations SET applied_at = '2001-02-03 04:05:06'").run();
    closeDatabase(db);
    const upgraded = fixture.replace(/\.db$/, '-node.db');
    fs.copyFileSync(fixture, upgraded);
    db = openDatabase(upgraded);
    runMigrations(db, MIGRATIONS);
    closeDatabase(db);
    node.fixtures[n] = { before: markers(fixture).length, after: markers(upgraded).length };
  }

  // Migration 034 refuses an invalid catalogue; the application keeps every
  // earlier migration and applies 034 once the catalogue is valid.
  const invalid = path.join(dbs, 'hist-033-invalid.db');
  fs.copyFileSync(path.join(dbs, 'hist-033.db'), invalid);
  db = openDatabase(invalid);
  db.prepare("UPDATE app_meta SET value = ? WHERE key = 'project_options.status_catalogue'").run(INVALID_033);
  closeDatabase(db);
  const attempt = path.join(scratch, 'invalid-attempt.db');
  fs.copyFileSync(invalid, attempt);
  db = openDatabase(attempt);
  try {
    runMigrations(db, MIGRATIONS);
    node.invalid = { failed: null };
  } catch (err) {
    node.invalid = { failed: err.message };
  }
  closeDatabase(db);
  node.invalid.markers = markers(attempt).length;

  // A failing statement in 050 and a refused marker for 060, in owned copies.
  const name050 = migrationNames[49];
  const name060 = migrationNames[59];
  const failing = partial(scratch, 60, {
    [name050]: `${fs.readFileSync(path.join(MIGRATIONS, name050), 'utf8')}\nINSERT INTO no_such_table VALUES (1);\n`,
  }, 'failing-050');
  const failed = path.join(scratch, 'failed-050.db');
  db = openDatabase(failed);
  try { runMigrations(db, failing); node.failure050 = { failed: null }; } catch (err) { node.failure050 = { failed: err.message }; }
  const hasTable = db.prepare("SELECT count(*) n FROM sqlite_schema WHERE name = 'note_creation_operations'").get().n;
  closeDatabase(db);
  node.failure050.markers = markers(failed).length;
  node.failure050.tableAfterFailure = hasTable;
  db = openDatabase(failed);
  runMigrations(db, MIGRATIONS);
  closeDatabase(db);
  node.failure050.markersAfterRetry = markers(failed).length;

  const refusing = partial(scratch, 60, {
    [name060]: `${fs.readFileSync(path.join(MIGRATIONS, name060), 'utf8')}\nCREATE TRIGGER refuse_marker BEFORE INSERT ON schema_migrations WHEN NEW.filename = '${name060}' BEGIN SELECT RAISE(ABORT, 'marker refused'); END;\n`,
  }, 'refusing-060');
  const refused = path.join(scratch, 'refused-060.db');
  db = openDatabase(refused);
  try { runMigrations(db, refusing); node.marker060 = { failed: null }; } catch (err) { node.marker060 = { failed: err.message, cause: String(err.cause?.message) }; }
  node.marker060.objects = db.prepare("SELECT count(*) n FROM sqlite_schema WHERE name IN ('social_prep_creation_operations', 'refuse_marker')").get().n;
  closeDatabase(db);
  node.marker060.markers = markers(refused).length;

  fs.writeFileSync(path.join(dbs, 'node.json'), JSON.stringify(node, null, 1));
  summary.push(`databases: fresh ${node.fresh.markers} markers; fixtures ${Object.entries(node.fixtures).map(([n, f]) => `${n}:${f.before}->${f.after}`).join(' ')}`);
  summary.push(`invalid 034: ${node.invalid.failed} (markers ${node.invalid.markers})`);
  summary.push(`failure 050: ${node.failure050.failed} markers ${node.failure050.markers} table ${node.failure050.tableAfterFailure} retry ${node.failure050.markersAfterRetry}`);
  summary.push(`marker 060: ${node.marker060.failed} / ${node.marker060.cause} objects ${node.marker060.objects} markers ${node.marker060.markers}`);
}

function verify() {
  const natives = fs.readdirSync(out).filter((n) => /^native-.*\.db$/.test(n)).sort();
  if (natives.length === 0) throw new Error('no native-*.db to verify');
  for (const name of natives) {
    const file = path.join(out, name);
    const before = markers(file);
    const db = openDatabase(file);
    runMigrations(db, MIGRATIONS);
    const integrity = db.pragma('integrity_check', { simple: true });
    const foreign = db.pragma('foreign_key_check').length;
    const journal = db.pragma('journal_mode', { simple: true });
    // The application's own filename query through its SQL function.
    db.prepare('SELECT count(*) FROM assets a WHERE cc_js_lower(a.extension) = ?').get('png');
    closeDatabase(db);
    const after = markers(file);
    const unchanged = JSON.stringify(before) === JSON.stringify(after);
    summary.push(`verify ${name}: markers ${after.length} unchanged ${unchanged} integrity ${integrity} fk-violations ${foreign} journal ${journal}`);
    if (!unchanged || integrity !== 'ok' || foreign !== 0 || after.length !== migrationNames.length) process.exitCode = 1;
  }
}

if (mode === 'generate') generate(); else verify();
console.log(summary.join('\n').slice(0, 4000));

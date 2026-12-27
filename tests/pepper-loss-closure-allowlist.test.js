// NAA-WP7-C-D08: the native irrecoverable-pepper closure may close only
// `accepted` operations of the atomic `database` execution model. Its closed
// allowlist (DATABASE_MODEL_TYPES in the native persistence::pepper_loss) must
// equal exactly the operation types every registered production adapter
// declares with that model, and its reserved outcome code must be refused to
// every adapter.
import { describe, it, expect } from 'vitest';
import fs from 'node:fs';
import { fileURLToPath } from 'node:url';
import {
  CLOSED_AFTER_PEPPER_LOSS,
  CLOSED_BY_OWNER,
  CreationAdapterContractError,
} from '../src/services/creation-operation-orchestrator.js';
import { createBookCreationAdapters } from '../src/services/book-creation-operations.js';
import { createChapterCreationAdapters } from '../src/services/chapter-creation-operations.js';
import { createNoteCreationAdapters } from '../src/services/note-creation-operations.js';
import { createProcessingPresetCreationAdapters } from '../src/services/processing-preset-creation-operations.js';
import { createProjectAssetCategoryCreationAdapters } from '../src/services/project-asset-category-creation-operations.js';
import { createProjectOptionCreationAdapters } from '../src/services/project-option-creation-operations.js';
import { createReleaseCreationAdapters } from '../src/services/release-creation-operations.js';
import { createReleaseSignatureCreationAdapters } from '../src/services/release-signature-creation-operations.js';
import { createSettingsCreationAdapters } from '../src/services/settings-creation-operations.js';
import { createSocialPrepCreationAdapters } from '../src/services/social-prep-creation-operations.js';
import { createWidgetAdapter } from './helpers/creation-fixture-domain.js';

const NATIVE_SOURCE = fileURLToPath(new URL('../native/creatorcrate-native/src/persistence/pepper_loss.rs', import.meta.url));

function nativeAllowlist() {
  const source = fs.readFileSync(NATIVE_SOURCE, 'utf8');
  const match = source.match(/pub const DATABASE_MODEL_TYPES: \[&str; (\d+)\] = \[([^\]]*)\];/);
  expect(match).not.toBeNull();
  const types = [...match[2].matchAll(/"([^"]+)"/g)].map((found) => found[1]);
  expect(types).toHaveLength(Number(match[1]));
  return types;
}

function registeredAdapters() {
  return [
    ...createBookCreationAdapters(),
    ...createChapterCreationAdapters({ reads: { find: async () => null } }),
    ...createNoteCreationAdapters({
      reads: { notes: { created: async () => new Map() }, books: { find: async () => null, chapter: async () => ({}) }, projects: { find: async () => null } },
    }),
    ...createProcessingPresetCreationAdapters({ reads: { createdPresets: async () => new Map() } }),
    // Both completions of the disabled category type are the database model.
    ...createProjectAssetCategoryCreationAdapters({ projectsRoot: '/unused-projects-root' }),
    ...createProjectAssetCategoryCreationAdapters({ projectsRoot: '/unused-projects-root', completion: 'native' }),
    ...createProjectOptionCreationAdapters(),
    ...createReleaseCreationAdapters({ reads: { projects: { find: async () => null }, assets: { context: async () => null } } }),
    ...createReleaseSignatureCreationAdapters(),
    ...createSettingsCreationAdapters(),
    ...createSocialPrepCreationAdapters({ reads: { find: async () => null } }),
  ];
}

describe('irrecoverable-pepper closure allowlist (NAA-WP7-C-D08)', () => {
  it('equals the operation types every registered adapter declares with the database model', () => {
    const adapters = registeredAdapters();
    expect(adapters.length).toBeGreaterThan(0);
    for (const adapter of adapters) {
      expect(adapter.execution, adapter.operationType).toBe('database');
    }
    const database = [...new Set(adapters.filter((adapter) => adapter.execution === 'database').map((adapter) => adapter.operationType))].sort();
    expect(nativeAllowlist().sort()).toEqual(database);
  });

  it('reserves the closure outcome code beside the owner Close code', () => {
    expect(CLOSED_AFTER_PEPPER_LOSS).toBe('CLOSED_AFTER_PEPPER_LOSS');
    for (const code of [CLOSED_AFTER_PEPPER_LOSS, CLOSED_BY_OWNER]) {
      expect(() => createWidgetAdapter({}, { refusalCodes: [code] })).toThrow(CreationAdapterContractError);
    }
    expect(() => createWidgetAdapter({}, { refusalCodes: ['WIDGET_PART_REFUSED'] })).not.toThrow();
  });
});

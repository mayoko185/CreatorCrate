import { describe, it, expect } from 'vitest';
import { isManagedBackupFilename } from '../../src/storage/backup-storage.js';

describe('isManagedBackupFilename', () => {
  it('accepts application-generated names', () => {
    expect(isManagedBackupFilename('creatorcrate-2026-07-29T192447Z.sqlite')).toBe(true);
    expect(isManagedBackupFilename('creatorcrate-2026-07-29T192447Z-3.sqlite')).toBe(true);
  });

  it('rejects unmanaged names, including staging/rollback artifacts', () => {
    expect(isManagedBackupFilename('creatorcrate-2026-07-29T192447Z.sqlite.staging')).toBe(false);
    expect(isManagedBackupFilename('creatorcrate.db.rollback')).toBe(false);
    expect(isManagedBackupFilename('random.sqlite')).toBe(false);
    expect(isManagedBackupFilename('../../etc/passwd')).toBe(false);
  });
});

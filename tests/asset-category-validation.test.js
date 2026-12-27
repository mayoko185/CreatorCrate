import { describe, expect, it } from 'vitest';
import { AssetCategoryValidationError, parseEnabledField, validateCategoryInput } from '../src/services/asset-category-validation.js';

const errorsOf = (input) => {
  try {
    validateCategoryInput(input);
    return {};
  } catch (error) {
    expect(error).toBeInstanceOf(AssetCategoryValidationError);
    return error.errors;
  }
};

describe('asset category validation', () => {
  describe('enabled form parsing', () => {
    it.each([
      ['1', true], ['on', true], ['true', true], ['0', false], ['off', false], ['false', false], [['0', '1'], true], [['1', '0'], true],
    ])('parses %j', (value, expected) => {
      expect(parseEnabledField(value)).toBe(expected);
    });

    it('uses a deliberate creation default only when the field is absent', () => {
      expect(parseEnabledField(undefined, { defaultValue: true })).toBe(true);
      expect(parseEnabledField('0', { defaultValue: true })).toBe(false);
    });

    it.each([undefined, null, '', '2', ['0', '1', '1'], ['0', 'on'], true, {}])('rejects %j', (value) => {
      expect(() => parseEnabledField(value)).toThrow(AssetCategoryValidationError);
    });
  });

  it('tells a display name and a slug apart', () => {
    expect(Object.keys(errorsOf({ displayName: 'My Cool Category!', directorySlug: 'Not Valid Slug' }))).toEqual(['directorySlug']);
    expect(Object.keys(errorsOf({ displayName: '  ', directorySlug: 'valid-slug' }))).toEqual(['displayName']);
    expect(Object.keys(errorsOf({ displayName: 'a'.repeat(101), directorySlug: 'valid-slug' }))).toEqual(['displayName']);
    expect(validateCategoryInput({ displayName: " Client's Final Cuts! ", directorySlug: 'client-final-cuts' }))
      .toEqual({ displayName: "Client's Final Cuts!", directorySlug: 'client-final-cuts' });
  });

  it.each(['final', 'exports-full', 'a1-b2-c3'])('accepts the slug %j', (directorySlug) => {
    expect(errorsOf({ displayName: 'Valid Name', directorySlug })).toEqual({});
  });

  it.each([
    '', '.', '..', '/etc/passwd', 'C:\\Windows', 'C:/Windows', 'foo/bar', 'foo\\bar', '../escape', 'foo/../bar', 'foo\0bar', 'foo\tbar', 'foo\nbar',
    'source.', 'source ', 'project.json', 'PROJECT.JSON', 'Project.Json', 'CON', 'con', 'PRN', 'aux', 'NUL', 'COM1', 'com9', 'LPT1', 'lpt9',
    'Final', 'source_final', 'source--final', '-source', 'source-',
  ])('rejects the slug %j', (directorySlug) => {
    expect(errorsOf({ displayName: 'Valid Name', directorySlug }).directorySlug).toBeTruthy();
  });
});

import { isValidRevisionDirName, isValidStagingDirName } from '../storage/preview-cache.js';

/**
 * What a committed generated-image publication and a publication intent are:
 * the one canonical representation the application makes, sends to CreatorCrate
 * Core and takes from it (src/native/generated-image-publication-client.js).
 * Core keeps the index and applies the same rules to whatever it is sent
 * (native/creatorcrate-native/src/persistence/publications.rs).
 *
 * A publication is always one complete snapshot: the parent and exactly one
 * `thumbnail` and one `preview` derivative. Paths are derived elsewhere from
 * configured roots, IDs, and the recorded directory basenames.
 */

export const GENERATED_IMAGE_DERIVATIVE_KINDS = Object.freeze(['thumbnail', 'preview']);
const DERIVATIVE_FORMATS = new Set(['webp', 'png']);
const SOURCE_PREVIEW_QUALITIES = new Set(['merged', 'thumbnail']);
const HEX16_RE = /^[0-9a-f]{16}$/;

export class InvalidGeneratedImagePublicationError extends Error {
  constructor(message) {
    super(message);
    this.name = 'InvalidGeneratedImagePublicationError';
  }
}

function invalid(message) {
  throw new InvalidGeneratedImagePublicationError(message);
}

function requirePositiveInteger(value, name) {
  if (!Number.isSafeInteger(value) || value < 1) invalid(`${name} must be a positive integer.`);
  return value;
}

function requireNonNegativeInteger(value, name) {
  if (!Number.isSafeInteger(value) || value < 0) invalid(`${name} must be a nonnegative integer.`);
  return value;
}

function requireNonEmptyString(value, name) {
  if (typeof value !== 'string' || value.length === 0) invalid(`${name} must be a non-empty string.`);
  return value;
}

function nullable(value, validate) {
  return value === undefined || value === null ? null : validate(value);
}

function requireRevision(value, name) {
  if (typeof value !== 'string' || !HEX16_RE.test(value)) invalid(`${name} is invalid.`);
  return value;
}

function requireRevisionDirectory(value, revision, name) {
  if (!isValidRevisionDirName(value) || !value.startsWith(`r-${revision}-`)) {
    invalid(`${name} is invalid.`);
  }
  return value;
}

function normalizeDerivative(input, kind) {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    invalid(`${kind} derivative is missing.`);
  }
  if (!DERIVATIVE_FORMATS.has(input.format)) invalid(`${kind} derivative format is unsupported.`);
  return Object.freeze({
    format: input.format,
    width: requirePositiveInteger(input.width, `${kind} width`),
    height: requirePositiveInteger(input.height, `${kind} height`),
    sizeBytes: requireNonNegativeInteger(input.sizeBytes, `${kind} sizeBytes`),
    generationIdentity: nullable(input.generationIdentity, (value) => {
      if (typeof value !== 'string' || !HEX16_RE.test(value)) invalid(`${kind} generation identity is invalid.`);
      return value;
    }),
  });
}

/**
 * Validate and normalize a complete committed-publication snapshot. This is
 * the one canonical representation used for writes and returned by reads.
 * Optional legacy fields normalize `undefined` to `null`; they are never
 * replaced with invented defaults.
 *
 * @returns {Readonly<{
 *   projectId: number, assetId: number, directoryName: string, revision: string,
 *   generatedAt: string, cacheSchemaVersion: number, derivativeConfigVersion: number,
 *   sourceRelativePath: string, sourceSizeBytes: number, sourceMtime: string,
 *   sourceGeneration: number, policyFingerprint: string|null, animated: boolean|null,
 *   frameCount: number|null, sourcePreviewQuality: 'merged'|'thumbnail'|null,
 *   generationIdentityVersion: number|null, sourceInputFingerprint: string|null,
 *   derivatives: Readonly<{ thumbnail: object, preview: object }>,
 * }>}
 * @throws {InvalidGeneratedImagePublicationError}
 */
export function normalizeGeneratedImagePublication(input) {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    invalid('Publication must be an object.');
  }
  const revision = requireRevision(input.revision, 'revision');
  const derivativesInput = input.derivatives;
  if (typeof derivativesInput !== 'object' || derivativesInput === null || Array.isArray(derivativesInput)) {
    invalid('Publication derivatives are missing.');
  }
  const kinds = Object.keys(derivativesInput);
  if (kinds.length !== GENERATED_IMAGE_DERIVATIVE_KINDS.length
    || !GENERATED_IMAGE_DERIVATIVE_KINDS.every((kind) => kinds.includes(kind))) {
    invalid('Publication must contain exactly the thumbnail and preview derivatives.');
  }
  const derivatives = Object.freeze({
    thumbnail: normalizeDerivative(derivativesInput.thumbnail, 'thumbnail'),
    preview: normalizeDerivative(derivativesInput.preview, 'preview'),
  });

  const generationIdentityVersion = nullable(
    input.generationIdentityVersion,
    (value) => requirePositiveInteger(value, 'generationIdentityVersion'),
  );
  // Identities are all-or-none, as in meta.json: a partial set is never proof.
  const identityCount = GENERATED_IMAGE_DERIVATIVE_KINDS
    .filter((kind) => derivatives[kind].generationIdentity !== null).length;
  if (generationIdentityVersion === null ? identityCount !== 0 : identityCount !== 2) {
    invalid('Generation identities must be all present or all absent.');
  }

  return Object.freeze({
    projectId: requirePositiveInteger(input.projectId, 'projectId'),
    assetId: requirePositiveInteger(input.assetId, 'assetId'),
    directoryName: requireRevisionDirectory(input.directoryName, revision, 'directoryName'),
    revision,
    generatedAt: requireNonEmptyString(input.generatedAt, 'generatedAt'),
    cacheSchemaVersion: requirePositiveInteger(input.cacheSchemaVersion, 'cacheSchemaVersion'),
    derivativeConfigVersion: requirePositiveInteger(input.derivativeConfigVersion, 'derivativeConfigVersion'),
    sourceRelativePath: requireNonEmptyString(input.sourceRelativePath, 'sourceRelativePath'),
    sourceSizeBytes: requireNonNegativeInteger(input.sourceSizeBytes, 'sourceSizeBytes'),
    sourceMtime: requireNonEmptyString(input.sourceMtime, 'sourceMtime'),
    sourceGeneration: requireNonNegativeInteger(input.sourceGeneration, 'sourceGeneration'),
    sourceInputFingerprint: nullable(input.sourceInputFingerprint, (value) => {
      if (typeof value !== 'string' || !/^[0-9a-f]{64}$/.test(value)) invalid('sourceInputFingerprint is invalid.');
      return value;
    }),
    policyFingerprint: nullable(input.policyFingerprint, (value) => {
      if (typeof value !== 'string' || !HEX16_RE.test(value)) invalid('policyFingerprint is invalid.');
      return value;
    }),
    animated: nullable(input.animated, (value) => {
      if (typeof value !== 'boolean') invalid('animated must be a boolean.');
      return value;
    }),
    frameCount: nullable(input.frameCount, (value) => requirePositiveInteger(value, 'frameCount')),
    sourcePreviewQuality: nullable(input.sourcePreviewQuality, (value) => {
      if (!SOURCE_PREVIEW_QUALITIES.has(value)) invalid('sourcePreviewQuality is invalid.');
      return value;
    }),
    generationIdentityVersion,
    derivatives,
  });
}

/** The candidate a writer is about to publish, validated. */
export function normalizePublicationIntent(input) {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    invalid('Publication intent must be an object.');
  }
  const expectedRevision = requireRevision(input.expectedRevision, 'expectedRevision');
  const candidateDirectoryName = requireRevisionDirectory(
    input.candidateDirectoryName, expectedRevision, 'candidateDirectoryName',
  );
  const previousDirectoryName = nullable(input.previousDirectoryName, (value) => {
    if (!isValidRevisionDirName(value) || value === candidateDirectoryName) {
      invalid('previousDirectoryName is invalid.');
    }
    return value;
  });
  if (!isValidStagingDirName(input.stagingDirectoryName)) invalid('stagingDirectoryName is invalid.');
  return {
    projectId: requirePositiveInteger(input.projectId, 'projectId'),
    assetId: requirePositiveInteger(input.assetId, 'assetId'),
    candidateDirectoryName,
    stagingDirectoryName: input.stagingDirectoryName,
    expectedRevision,
    previousDirectoryName,
  };
}

/**
 * What a posting helper reads and changes of its Social Preparation session
 * (`helper_read`, `helper_change`), for ordinary application-graph tests: Core
 * takes a capability only from its own authentication owner, which the stand-in
 * (native-authentication-double.js) is not. Answered over the test's database
 * in Core's shapes (native/creatorcrate-native/src/helper.rs and
 * persistence/social_prep.rs), so the production client, services and routes
 * run unchanged. Never evidence of Core's own behavior.
 */
import { createHash } from 'node:crypto';

const digestOf = (capability) => createHash('sha256').update(capability, 'utf8').digest('hex');
const CAPABILITY = /^[A-Za-z0-9_-]{43}$/;
const LINKS = /^https?:\/\/[^\s/]/i;
const FOLLOWS = {
  pending: ['pending', 'starting', 'staging', 'failed', 'cancelled'],
  starting: ['starting', 'preparing', 'uploading', 'auth_required', 'prepared', 'failed', 'cancelled'],
  preparing: ['preparing', 'uploading', 'auth_required', 'prepared', 'failed', 'cancelled'],
  uploading: ['uploading', 'auth_required', 'prepared', 'failed', 'cancelled'],
  staging: ['staging', 'ready', 'failed', 'cancelled'],
};
const RUNNING = "('pending', 'starting', 'preparing', 'uploading', 'staging')";

class Refused extends Error {
  constructor(code, fields = {}) {
    super(code);
    this.code = code;
    this.fields = fields;
  }
}

/** Whether `evidence` is a capability, as Core admits one: by its form alone. */
export const isCapability = (evidence) => typeof evidence === 'string' && CAPABILITY.test(evidence);

/** @param {() => import('better-sqlite3').Database} database */
export function createHelperSessionDouble(database) {
  // The session `id` that `digest` is the bearer token of, for its attempt or
  // for what comes afterwards: the capability first, its deadline, its state.
  function authorized(db, id, digest, { afterwards }) {
    const session = db.prepare('SELECT * FROM social_prep_sessions WHERE id = ?').get(id);
    if (!session || session.media_token_hash !== digest) throw new Refused('token_invalid');
    const deadline = afterwards ? session.manual_confirmation_expires_at : session.attempt_deadline_at;
    if (!deadline || db.prepare("SELECT datetime('now') >= ?").pluck().get(deadline) === 1) throw new Refused('token_expired');
    if (afterwards) {
      if (['superseded', 'expired'].includes(session.state)) throw new Refused('attempt_superseded');
      if (!['redeemed', 'finished'].includes(session.state)) throw new Refused('attempt_not_eligible');
    } else {
      if (session.state === 'superseded') throw new Refused('attempt_superseded');
      if (session.state === 'finished') throw new Refused('attempt_finished');
      if (session.state !== 'redeemed') throw new Refused('attempt_not_active');
    }
    return session;
  }

  const ownPlatform = (db, session, platform) => db.prepare(
    'SELECT * FROM release_social_platforms WHERE release_id = ? AND session_id = ? AND platform = ?',
  ).get(session.release_id, session.id, platform);

  function completion(db, releaseId) {
    return db.prepare(`SELECT COUNT(CASE WHEN status = 'posted' THEN 1 END) AS posted, COUNT(*) AS total
      FROM release_social_platforms WHERE release_id = ? AND is_selected = 1`).get(releaseId);
  }

  function linkable(db, session) {
    const eligible = db.prepare(`SELECT 1 FROM release_social_platforms WHERE session_id = ? AND is_selected = 1
      AND status IN ('ready', 'posted')`).get(session.id);
    if (!eligible) throw new Refused('release_link_not_eligible');
    const release = db.prepare(`SELECT r.id, r.project_id, r.patreon_url, r.archived_at, p.archived_at IS NOT NULL OR p.status = 'archived' AS closed
      FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?`).get(session.release_id);
    if (release.closed) throw new Refused('RELEASE_PARENT_ARCHIVED', { project: String(release.project_id) });
    if (release.archived_at) throw new Refused('RELEASE_ARCHIVED');
    return { ...release, link: release.patreon_url || null };
  }

  const READS = {
    status(db, session) {
      return [
        [131, session.id, session.release_id, session.state, session.attempt_deadline_at],
        ...db.prepare(`SELECT platform, status, detail_code, attempts, prepared_at, posted_at, is_selected FROM release_social_platforms
          WHERE session_id = ? ORDER BY platform`).raw().all(session.id).map((row) => [133, ...row]),
      ];
    },
    prepared(db, session) {
      const release = db.prepare(`SELECT r.title, r.description, p.project_dir,
          (SELECT value FROM app_meta WHERE key = 'open_locally.windows_projects_path')
        FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?`).raw().get(session.release_id);
      return [
        ...READS.status(db, session),
        [137, ...release],
        ...db.prepare(`SELECT asset_id, role, sort_order, filename, extension, mime_type, size_bytes, relative_path, is_present
          FROM social_prep_session_assets WHERE session_id = ? ORDER BY sort_order, asset_id`).raw().all(session.id).map((row) => [138, ...row]),
      ];
    },
    posted(db, session, { platform }) {
      const own = ownPlatform(db, session, platform);
      if (!own) throw new Refused('confirmation_target_not_owned');
      if (own.is_selected !== 1) throw new Refused('confirmation_conflict');
      const { posted, total } = completion(db, session.release_id);
      return [[133, own.platform, own.status, own.detail_code, own.attempts, own.prepared_at, own.posted_at, own.is_selected], [134, posted, total]];
    },
    link: (db, session) => [[135, linkable(db, session).link]],
    asset(db, session, { asset }) {
      const given = db.prepare('SELECT project_id FROM social_prep_session_assets WHERE session_id = ? AND asset_id = ?').get(session.id, asset);
      if (!given) throw new Refused('asset_not_in_preparation');
      const file = db.prepare(`SELECT p.project_dir, a.relative_path, a.filename, a.mime_type FROM assets a JOIN projects p ON p.id = a.project_id
        WHERE a.id = ? AND a.project_id = ?`).raw().get(asset, given.project_id);
      if (!file) throw new Refused('asset_unavailable');
      return [[136, ...file]];
    },
  };

  const CHANGES = {
    redeem(db, digest, { token_digest: tokenDigest }) {
      const session = db.prepare(`UPDATE social_prep_sessions SET state = 'redeemed', media_token_hash = ?, redeemed_at = datetime('now'),
          attempt_deadline_at = datetime('now', '+30 minutes'), manual_confirmation_expires_at = datetime('now', '+24 hours'),
          updated_at = datetime('now')
        WHERE state = 'issued' AND intent_hash = ? AND expires_at > datetime('now') RETURNING id, release_id`).get(tokenDigest, digest);
      if (!session) throw new Refused('invalid_intent');
      return { session_id: session.id, release_id: session.release_id };
    },
    report(db, digest, fields) {
      const session = authorized(db, fields.session, digest, { afterwards: false });
      const own = ownPlatform(db, session, fields.platform);
      if (!own) {
        const known = db.prepare('SELECT 1 FROM release_social_platforms WHERE release_id = ? AND platform = ?').get(session.release_id, fields.platform);
        throw new Refused(known ? 'attempt_superseded' : 'platform_not_in_release');
      }
      if (!(FOLLOWS[own.status] ?? [own.status]).includes(fields.status)) throw new Refused('invalid_status_transition');
      const told = db.prepare(`UPDATE release_social_platforms SET status = @status, detail_code = @detail, message = @message,
          prepared_at = COALESCE(prepared_at, CASE WHEN @status = 'prepared' THEN datetime('now') END), updated_at = datetime('now')
        WHERE release_id = @release AND platform = @platform RETURNING attempts, prepared_at`).get({
        status: fields.status, detail: fields.detail_code ?? null, message: fields.message ?? null, release: session.release_id, platform: fields.platform,
      });
      if (!db.prepare(`SELECT 1 FROM release_social_platforms WHERE session_id = ? AND status IN ${RUNNING}`).get(session.id)) {
        db.prepare("UPDATE social_prep_sessions SET state = 'finished', updated_at = datetime('now') WHERE id = ?").run(session.id);
      }
      const projectId = db.prepare('SELECT project_id FROM releases WHERE id = ?').pluck().get(session.release_id);
      return { release_id: session.release_id, project_id: projectId, ...told };
    },
    posted(db, digest, fields) {
      const session = authorized(db, fields.session, digest, { afterwards: true });
      const own = ownPlatform(db, session, fields.platform);
      if (!own) throw new Refused('confirmation_target_not_owned');
      if (own.is_selected !== 1) throw new Refused('confirmation_conflict');
      if (own.status !== 'posted') {
        if (own.status !== 'ready') throw new Refused('platform_not_ready');
        db.prepare(`UPDATE release_social_platforms SET status = 'posted', posted_at = datetime('now'), updated_at = datetime('now')
          WHERE release_id = ? AND platform = ?`).run(session.release_id, fields.platform);
      }
      return { posted_at: ownPlatform(db, session, fields.platform).posted_at, ...completion(db, session.release_id) };
    },
    link(db, digest, fields) {
      const session = authorized(db, fields.session, digest, { afterwards: true });
      const release = linkable(db, session);
      const next = fields.link?.trim() || null;
      if (next !== null && !(LINKS.test(next) && URL.canParse(next))) {
        throw new Refused('RELEASE_INVALID', { patreonUrl: 'Release link must be a valid absolute HTTP or HTTPS URL.' });
      }
      const changed = release.link !== next;
      if (changed) {
        if (release.link !== (fields.expected_link || null)) {
          throw new Refused('RELEASE_LINK_CONFLICT', release.link === null ? {} : { releaseLink: release.link });
        }
        db.prepare("UPDATE releases SET patreon_url = ?, updated_at = datetime('now') WHERE id = ?").run(next, release.id);
      }
      return { release_id: release.id, project_id: release.project_id, changed };
    },
  };

  return {
    /** The records of one read under `capability`, a refusal among them. */
    read({ read, subject, query }, capability) {
      const db = database();
      try {
        const afterwards = read === 'posted' || read === 'link';
        const session = authorized(db, subject.slice('session:'.length), digestOf(capability), { afterwards });
        return READS[read](db, session, query);
      } catch (error) {
        if (error instanceof Refused) return [[130, error.code]];
        throw error;
      }
    },

    /** The `helper_change` outcome of one change under `capability`. */
    change(fields, capability) {
      const db = database();
      const outcome = {
        change: fields.change, outcome: 'committed', refusal: null, fields: {}, applied: null, recovered: false, failure: null,
      };
      try {
        outcome.applied = db.transaction(() => CHANGES[fields.change](db, digestOf(capability), fields)).immediate();
      } catch (error) {
        if (error instanceof Refused) return { ...outcome, outcome: 'refused', refusal: error.code, fields: error.fields };
        return { ...outcome, outcome: 'failed', failure: error.message };
      }
      return outcome;
    },
  };
}

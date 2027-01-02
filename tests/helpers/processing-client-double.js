/**
 * A stand-in of the processing client (src/native/processing-client.js) for tests
 * of what is before and behind it: it runs the jobs of a project one after
 * another, each once its plan was made, and tells of them as the client does. A
 * job's work is its `run(updateProgress)`, which a test's job maker gives it.
 */
import { randomUUID } from 'node:crypto';
import { createProcessingJobs } from '../../src/native/processing-client.js';
import { clientFailureFor, logProcessingJobLifecycle } from '../../src/services/processing-job-contract.js';

export function processingClientDouble({ applicationLogger = null, jobs: running = createProcessingJobs() } = {}) {
  const jobs = new Map();
  const queues = new Map();
  const tickets = new Map();
  const log = (level, event, job, details) => logProcessingJobLifecycle(applicationLogger, level, event, job, details);

  function told(job) {
    const settled = ['succeeded', 'failed', 'cancelled'].includes(job.state);
    return {
      id: job.id,
      projectId: job.projectId,
      state: job.state,
      progress: job.progress,
      result: job.state === 'succeeded' && job.present ? job.present(job.value) : null,
      error: job.state === 'failed' ? { ...clientFailureFor(job.error) } : null,
      report: settled && job.reports && job.state === 'succeeded' ? { state: 'published', summary: job.value, detail: 'available' } : null,
      planned: job.state === 'queued' ? null : job.planned,
      presentation: job.reports ? 'report' : 'result',
    };
  }

  async function run(job) {
    if (job.state === 'cancelled') return;
    try {
      job.planned = (await job.plan({ projectId: job.projectId, project: {} }))?.planned ?? null;
      job.state = 'running';
      log('info', 'processing.job.started', job);
      job.value = await job.run((progress) => { job.progress = { ...progress }; return true; });
      job.state = 'succeeded';
      log('info', 'processing.job.succeeded', job, { result: job.value });
    } catch (error) {
      job.error = error;
      job.state = 'failed';
      log('error', 'processing.job.failed', job, { error });
    }
  }

  return {
    reserveSubmission(projectId) {
      const end = running.begin();
      const ticket = Object.freeze({
        projectId,
        release() {
          if (!tickets.delete(ticket)) return false;
          end();
          return true;
        },
      });
      tickets.set(ticket, end);
      return ticket;
    },
    async submit({
      projectId, operation, assetCount, plan, present = null, presentation = 'result', reservation, run: work = async () => null,
    }) {
      const end = reservation ? tickets.get(reservation) : running.begin();
      if (!end) throw new TypeError('reservation must be an active submission reservation for projectId.');
      tickets.delete(reservation);
      const job = {
        id: randomUUID(), projectId, operation, assetCount, plan, present, reports: presentation === 'report', run: work, state: 'queued', progress: null, planned: null,
      };
      jobs.set(job.id, job);
      log('info', 'processing.job.queued', job);
      const before = queues.get(projectId) ?? Promise.resolve();
      queues.set(projectId, before.then(() => run(job)).finally(end));
      return job.id;
    },
    async getJob(id) {
      return jobs.has(id) ? told(jobs.get(id)) : null;
    },
    /** What `getJob` resolves with now. */
    peek: (id) => (jobs.has(id) ? told(jobs.get(id)) : null),
    forget: (id) => jobs.delete(id),
    getJobReport: async () => null,
    async cancel(id) {
      const job = jobs.get(id);
      if (job?.state !== 'queued') {
        log('warn', 'processing.job.cancel_rejected', job);
        return false;
      }
      job.state = 'cancelled';
      log('info', 'processing.job.cancelled', job);
      return true;
    },
    hasActiveJobs: running.hasActiveJobs,
    waitForIdle: running.waitForIdle,
  };
}

/** The summary Core publishes of a job that made these (native `reports.rs`), all of it registered. */
export function reportSummary(operation, { published = 0, replaced = 0, unchanged = 0 } = {}) {
  return {
    operation,
    sources: published + replaced + unchanged,
    outputs: published + replaced + unchanged,
    counts: { published, replaced, unchanged, not_published: 0, stopped: 0, not_attempted: 0, uncertain: 0 },
    registered: true,
  };
}

/**
 * The composition of an application graph (src/native/connected-recovery.js)
 * whose processing client is `processing` and whose recovery restricts a project
 * while `restricts(projectId)` says so.
 */
export function processingCompositionDouble(processing, restricts = () => false) {
  return {
    createRecovery: () => ({
      database: '0'.repeat(32),
      processingRestricted: async (projectId) => restricts(projectId),
      view: async (projectId) => ({
        processing_restricted: restricts(projectId), unadopted_legacy: { groups: 0, files: 0, gated: false }, entries: [], next: null,
      }),
    }),
    createProcessing: () => processing,
  };
}

/**
 * The job makers of the processing service, whose jobs do what `work` does for
 * their operation: `work[operation](projectId, assetIds, options, updateProgress)`.
 */
export function jobMakersOver(work) {
  const maker = (operation, kind, facts = () => ({})) => (projectId, assetIds, options) => ({
    kind,
    presentation: 'report',
    plan: async () => ({ specification: '{}', paths: assetIds.length, planned: { requested: assetIds.length, ...facts(assetIds, options) } }),
    run: (updateProgress) => work[operation](projectId, assetIds, options, updateProgress),
  });
  return {
    archiveCreateJob: maker('createArchives', 'archive_create'),
    watermarkCreateJob: maker('watermarkAssets', 'watermark_create', (assetIds) => ({ images: assetIds.length, archives: 0, skipped: 0, removed: 0 })),
    convertCreateJob: maker('convertAssets', 'convert_create', (_assetIds, options) => ({ format: options.format, originals: options.originalHandling })),
    workflowPromptEditJob: maker('editWorkflowPrompts', 'workflow_prompt_edit'),
  };
}

/**
 * What this process still does with a project's files itself (processing)
 * checks them before it acts, and replaces what it finds at a name. Neither may
 * overlap an action of CreatorCrate Core's on the project's files or
 * directories, so all such actions on a project hold the application's
 * coordinator together: the first takes it, the last gives it up, and in
 * between they go on beside each other, as Core decides which of them concern
 * the same names. An action that finds it held by anything else is refused at
 * once, never queued, and so is processing that arrives meanwhile (src/app.js).
 * Core's scans never take it and are held up by none of this.
 *
 * An action ends only once Core told what became of it or its session is over
 * (job-delivery.js), so giving the coordinator up never leaves one running.
 *
 * Transitional (MR-D13): it goes with the last operation of this process that
 * holds the coordinator, as in project-client.js.
 *
 * @param {ReturnType<import('../services/project-operation-coordinator.js').createProjectOperationCoordinator>} projectOperationCoordinator
 */
export function createProjectHold(projectOperationCoordinator) {
  if (!projectOperationCoordinator) throw new TypeError('createProjectHold requires the projectOperationCoordinator.');
  const holds = new Map();

  return Object.freeze({
    /** Whether Core is carrying out an action on the project for a request of this process now. */
    isActing: (projectId) => holds.has(projectId),

    /** Whether something else of this process has the project. */
    isHeldElsewhere: (projectId) => !holds.has(projectId) && projectOperationCoordinator.isActive(projectId),

    /**
     * Runs `action` within the hold of the project's actions; throws what
     * `busy()` makes, without running it, where anything else has the project.
     */
    async together(projectId, action, busy) {
      let hold = holds.get(projectId);
      while (hold?.ending) {
        // Given up already; the coordinator lets go within this turn.
        // eslint-disable-next-line no-await-in-loop
        await hold.ended;
        hold = holds.get(projectId);
      }
      if (!hold) {
        // `runAsync` alone would queue it behind other asynchronous work.
        if (projectOperationCoordinator.isActive(projectId)) throw busy();
        hold = { actions: 0, ending: false };
        const running = projectOperationCoordinator.runAsync(projectId, () => new Promise((resolve) => { hold.end = resolve; }));
        // Two turns after `running`, the coordinator has forgotten the project.
        hold.ended = running.then(() => {}).then(() => {}).then(() => { holds.delete(projectId); });
        holds.set(projectId, hold);
      }
      hold.actions += 1;
      try {
        return await action();
      } finally {
        hold.actions -= 1;
        if (hold.actions === 0) {
          hold.ending = true;
          hold.end();
          await hold.ended;
        }
      }
    },
  });
}

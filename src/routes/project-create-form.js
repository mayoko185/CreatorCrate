import { readRequestPageDefaults } from '../services/page-defaults-service.js';

export function createFormValues(values) {
  const formValues = { ...values };
  delete formValues.priority;
  delete formValues.plannedDate;
  delete formValues.publishedDate;
  delete formValues.planned_date;
  delete formValues.published_date;
  return formValues;
}

function createNewProjectFormValues(query, pageDefaultsService) {
  return {
    ...createFormValues(query),
    status: query.status === undefined
      ? pageDefaultsService.getSavedDefault('new_project', 'status')
      : pageDefaultsService.resolve('new_project', 'status', query.status),
    projectType: query.projectType === undefined
      ? pageDefaultsService.getSavedDefault('new_project', 'projectType')
      : pageDefaultsService.resolve('new_project', 'projectType', query.projectType),
  };
}

const toTagView = (tag) => ({ id: tag.id, displayName: tag.display_name });

/**
 * What a project form offers, read by CreatorCrate Core for this request:
 * `{ tags, pageDefaultsService }`, every tag and the page defaults over the
 * current Project option catalogues.
 */
export async function readProjectFormSources(req) {
  const [tags, pageDefaultsService] = await Promise.all([
    req.app.locals.tagService.listTags(), readRequestPageDefaults(req),
  ]);
  return { tags, pageDefaultsService };
}

/** `tags` and `pageDefaultsService` are `readProjectFormSources`'s. */
export function buildNewProjectFormModel({
  tags,
  pageDefaultsService,
  query = {},
  values,
  errors = {},
  selectedTagIds = [],
} = {}) {
  const statuses = pageDefaultsService.getOptionCatalogue('new_project', 'status')
    .filter(({ value }) => value !== 'archived');
  const projectTypes = pageDefaultsService.getOptionCatalogue('new_project', 'projectType');

  return {
    values: values === undefined
      ? createNewProjectFormValues(query, pageDefaultsService)
      : createFormValues(values),
    errors,
    statuses,
    projectTypes,
    tags: tags.map(toTagView),
    selectedTagIds,
    resetValues: values === undefined ? null : {
      ...createNewProjectFormValues({}, pageDefaultsService),
      'tagIds[]': [],
    },
  };
}

/**
 * Option lists for a host's Edit Project dialog, rendered without a project:
 * every open loads that project's values and current tags from
 * GET /projects/:id/edit. The lists match Project Detail's edit form. Its
 * sources are `readProjectFormSources`'s.
 */
export function buildProjectEditDialogFormModel({ tags, pageDefaultsService }) {
  return {
    values: {},
    errors: {},
    statuses: pageDefaultsService.getOptionCatalogue('new_project', 'status'),
    projectTypes: pageDefaultsService.getOptionCatalogue('projects', 'projectType')
      .filter(({ value }) => value !== 'all'),
    tags: tags.map(toTagView),
    selectedTagIds: [],
  };
}

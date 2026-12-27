//! The releases as the application's pages show them: a list, one with
//! everything of it, a project's, the Dashboard and a range of the Calendar.
//! Fixed statements chosen by typed queries (`crate::catalogue`), each read
//! one snapshot (`super::super::browsing`).
//!
//! **Dates.** What is due, overdue or today depends on the day where the
//! application is. A read never decides that: it is told the days.
//!
//! **Archived projects.** What asks for work (the Dashboard, a schedule
//! filter) leaves out every release of an archived project; what tells of
//! releases (a project's own, the Calendar, a list for one asset) does not.

use rusqlite::{OptionalExtension, params, params_from_iter, types::Value};

use super::super::browsing::{self, Conditions, SLIDE_COLUMNS, containing, direction, list, rows};
use super::super::{Store, social_prep};
use crate::reads::snapshot::{Halt, Snapshot};

type Written = Result<(), Halt>;

/// The records of these reads, after the helper's.
pub mod tag {
    /// A release of a list: its own values, its project's, how many assets it
    /// has and how many of those are missing, and what the read adds.
    pub const LISTED: u8 = 150;
    /// Likewise one of a project's that is still to be published.
    pub const ACTIVE: u8 = 151;
    /// An asset of the last release shown, with its role and order.
    pub const MEMBER: u8 = 152;
    /// Totals, by read.
    pub const TOTALS: u8 = 153;
    /// A day and what it has: overdue, scheduled, published.
    pub const DAY: u8 = 154;
    /// A day without a release.
    pub const OPEN_DAY: u8 = 155;
    /// What is next of a project: the release, its title, date and time; how
    /// many have no date; when one was last published.
    pub const NEXT: u8 = 156;
    /// A project's main image: the selection, then its asset.
    pub const COVER: u8 = 157;
    /// A release that can still be given assets: id, title, its project's status.
    pub const TARGET: u8 = 158;
    /// An asset asked for: id, project, whether it is present.
    pub const STATE: u8 = 159;
}

const RELEASE: &str = "r.id, r.project_id, r.title, r.description, r.notes, r.planned_date, r.planned_time, r.published_date,
    r.patreon_url, r.created_at, r.updated_at, r.archived_at, p.status";
const FROM: &str = "FROM releases r JOIN projects p ON p.id = r.project_id";
/// A release still to be published, of a project that is not archived.
const DUE: &str = "r.archived_at IS NULL AND r.published_date IS NULL AND p.archived_at IS NULL AND p.status <> 'archived'";
/// The day a release is shown on.
const DAY: &str = "CASE WHEN r.published_date IS NOT NULL THEN r.published_date ELSE r.planned_date END";
/// Those with a time come before those of the same day without one.
const DUE_ORDER: &str = "r.planned_date ASC, (NULLIF(r.planned_time, '') IS NULL) ASC, NULLIF(r.planned_time, '') ASC, r.created_at ASC, r.id ASC";

fn assets(missing: bool) -> String {
    format!(
        "(SELECT COUNT(*) FROM release_assets ra JOIN assets a ON a.id = ra.asset_id AND a.project_id = r.project_id
          WHERE ra.release_id = r.id{})",
        if missing { " AND a.is_present = 0" } else { "" }
    )
}

/// The values of [`tag::LISTED`].
fn listed() -> String {
    format!("{RELEASE}, p.title, p.project_type, p.updated_at, {}, {}", assets(false), assets(true))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    Any,
    Overdue,
    Today,
    Upcoming,
    Unscheduled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Updated,
    Created,
    Planned,
    Title,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseList {
    pub search: Option<String>,
    pub projects: Vec<i64>,
    pub types: Vec<String>,
    /// Only releases that have this asset.
    pub asset: Option<i64>,
    pub schedule: Schedule,
    pub today: String,
    pub include_archived: bool,
    /// Whether releases of archived projects are left out.
    pub active_projects: bool,
    pub sort: Sort,
    pub descending: bool,
    pub page: i64,
    pub size: i64,
}

/// The days a Dashboard is about, and how much of each list it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Days {
    pub today: String,
    /// The last day of the week that begins today.
    pub week_end: String,
    pub tomorrow: String,
    /// The days of the strip, the last left out.
    pub strip: (String, String),
    pub later: i64,
    pub undated: i64,
    pub published: i64,
    pub open_days: i64,
    pub projects: i64,
    /// Releases to tell whatever the lists show.
    pub retained: Vec<i64>,
}

fn list_conditions(query: &ReleaseList) -> Conditions {
    let mut conditions = Conditions::default();
    if let Some(search) = &query.search {
        conditions.with(
            "(r.title LIKE ? ESCAPE '\\' OR r.description LIKE ? ESCAPE '\\' OR r.notes LIKE ? ESCAPE '\\' OR p.title LIKE ? ESCAPE '\\')",
            std::array::from_fn::<_, 4, _>(|_| containing(search)),
        );
    }
    if !query.projects.is_empty() {
        conditions.with("r.project_id IN (SELECT value FROM json_each(?))", [list(&query.projects)]);
    }
    if !query.types.is_empty() {
        conditions.with("p.project_type IN (SELECT value FROM json_each(?))", [list(&query.types)]);
    }
    if let Some(asset) = query.asset {
        conditions.with(
            "EXISTS (SELECT 1 FROM release_assets ra JOIN assets a ON a.id = ra.asset_id
              WHERE ra.release_id = r.id AND ra.asset_id = ? AND a.project_id = r.project_id)",
            [Value::Integer(asset)],
        );
    }
    let compared = match query.schedule {
        Schedule::Any => {
            if !query.include_archived {
                conditions.all("r.archived_at IS NULL");
            }
            if query.active_projects {
                conditions.all(browsing::ACTIVE_PROJECT);
            }
            return conditions;
        }
        Schedule::Unscheduled => {
            conditions.all(DUE);
            conditions.all("r.planned_date IS NULL");
            return conditions;
        }
        Schedule::Overdue => "<",
        Schedule::Today => "=",
        Schedule::Upcoming => ">",
    };
    conditions.all(DUE);
    conditions.with(format!("r.planned_date IS NOT NULL AND r.planned_date {compared} ?"), [Value::Text(query.today.clone())]);
    conditions
}

fn order(sort: Sort, descending: bool) -> String {
    let dir = direction(descending);
    match sort {
        Sort::Updated => format!("r.updated_at {dir}, r.id DESC"),
        Sort::Created => format!("r.created_at {dir}, r.id DESC"),
        Sort::Title => format!("r.title COLLATE NOCASE {dir}, r.id DESC"),
        Sort::Planned => format!(
            "(r.planned_date IS NULL) ASC, date(r.planned_date) {dir}, (r.planned_time IS NULL) ASC, r.planned_time {dir}, r.updated_at DESC, r.id DESC"
        ),
    }
}

impl Store {
    fn every(&self, out: &mut Snapshot<'_>, kind: u8, sql: &str, params: impl rusqlite::Params) -> Written {
        rows(out, kind, &mut self.conn.prepare(sql)?, params)
    }

    /// [`Store::every`] with as many of `values` as the statement numbers.
    fn asked(&self, out: &mut Snapshot<'_>, kind: u8, sql: &str, values: &[Value]) -> Written {
        let mut statement = self.conn.prepare(sql)?;
        let count = statement.parameter_count();
        rows(out, kind, &mut statement, params_from_iter(&values[..count]))
    }

    /// Where the platforms of the releases `ids` stand, `ids` being a query of
    /// ids and `values` what it is asked with.
    fn platforms(&self, out: &mut Snapshot<'_>, ids: &str, values: &[Value]) -> Written {
        self.asked(
            out,
            social_prep::tag::PLATFORM,
            &format!(
                "SELECT release_id, platform, is_selected, status, attempts, prepared_at, posted_at, updated_at FROM release_social_platforms
                 WHERE release_id IN ({ids}) ORDER BY release_id ASC,
                     CASE platform WHEN 'patreon' THEN 0 WHEN 'x' THEN 1 WHEN 'bluesky' THEN 2 ELSE 3 END, platform ASC"
            ),
            values,
        )
    }

    /// One page of the releases that match, each with where its platforms
    /// stand. The totals hold how many match, the page answered, how many
    /// pages there are and whether there is any release at all.
    pub fn browse_releases(&self, out: &mut Snapshot<'_>, query: &ReleaseList) -> Written {
        let conditions = list_conditions(query);
        let matching = conditions.sql();
        let total: i64 =
            self.conn.query_row(&format!("SELECT COUNT(*) {FROM} WHERE {matching}"), params_from_iter(conditions.params()), |row| row.get(0))?;
        let any: i64 = self.conn.query_row("SELECT EXISTS (SELECT 1 FROM releases)", [], |row| row.get(0))?;
        let pages = ((total + query.size - 1) / query.size).max(1);
        let page = query.page.clamp(1, pages);
        out.numbers(tag::TOTALS, &[total, page, pages, any])?;
        let shown = format!("{FROM} WHERE {matching} ORDER BY {} LIMIT ? OFFSET ?", order(query.sort, query.descending));
        let values: Vec<Value> =
            conditions.params().cloned().chain([Value::Integer(query.size), Value::Integer((page - 1) * query.size)]).collect();
        self.every(out, tag::LISTED, &format!("SELECT {} {shown}", listed()), params_from_iter(&values))?;
        self.platforms(out, &format!("SELECT id FROM (SELECT r.id AS id {shown})"), &values)
    }

    /// One release with its project and where its platforms stand, and with
    /// `complete` everything its own page shows: its assets, the project's
    /// categories and what can be done about its preparation. Nothing without
    /// the release.
    pub fn browse_release(&self, out: &mut Snapshot<'_>, release: i64, complete: bool) -> Written {
        self.every(out, browsing::tag::RELEASE, &format!("SELECT {RELEASE} {FROM} WHERE r.id = ?1"), [release])?;
        let project: Option<i64> =
            self.conn.query_row("SELECT project_id FROM releases WHERE id = ?1", [release], |row| row.get(0)).optional()?;
        let Some(project) = project else { return Ok(()) };
        self.browse_project_record(out, project)?;
        self.platforms(out, "?1", &[Value::Integer(release)])?;
        if !complete {
            return Ok(());
        }
        self.members(out, "?1", &[Value::Integer(release)])?;
        self.categories(out, project)?;
        self.browse_action(out, release)
    }

    /// The assets of the releases `ids`, in the order of each.
    fn members(&self, out: &mut Snapshot<'_>, ids: &str, values: &[Value]) -> Written {
        self.asked(
            out,
            tag::MEMBER,
            &format!(
                "SELECT ra.release_id, ra.asset_id, ra.role, ra.sort_order, ra.created_at, a.project_id, a.category_id, a.relative_path,
                        a.nested_path, a.filename, a.extension, a.mime_type, a.size_bytes, a.modified_at, a.source_animated, a.source_generation,
                        a.is_present, a.last_seen_at, a.missing_since, a.created_at, a.updated_at
                 FROM release_assets ra JOIN releases r ON r.id = ra.release_id JOIN assets a ON a.id = ra.asset_id AND a.project_id = r.project_id
                 WHERE ra.release_id IN ({ids}) ORDER BY ra.release_id ASC, ra.sort_order ASC, ra.asset_id ASC"
            ),
            values,
        )
    }

    /// What a project's own page shows of its releases: those still to be
    /// published, `active` at most, and the `recent` last changed with their
    /// assets, each with where its platforms stand. The totals hold how many
    /// releases it has and how many of its missing assets one still needs.
    pub fn browse_project_releases(&self, out: &mut Snapshot<'_>, project: i64, active: i64, recent: i64) -> Written {
        let (count, missing): (i64, i64) = self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM releases WHERE project_id = ?1),
                    (SELECT COUNT(DISTINCT a.id) FROM release_assets ra JOIN assets a ON a.id = ra.asset_id AND a.project_id = ?1
                     JOIN releases r ON r.id = ra.release_id AND r.project_id = ?1 WHERE a.is_present = 0 AND r.archived_at IS NULL)",
            [project],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        out.numbers(tag::TOTALS, &[count, missing])?;
        let unpublished = format!(
            "{FROM} WHERE r.project_id = ?1 AND r.archived_at IS NULL AND r.published_date IS NULL
             ORDER BY (r.planned_date IS NULL), r.planned_date ASC, r.updated_at DESC LIMIT ?2"
        );
        let last = format!("{FROM} WHERE r.project_id = ?1 ORDER BY r.updated_at DESC LIMIT ?3");
        let values = [project, active, recent].map(Value::Integer);
        self.asked(out, tag::ACTIVE, &format!("SELECT {RELEASE} {unpublished}"), &values)?;
        self.asked(out, tag::LISTED, &format!("SELECT {RELEASE} {last}"), &values)?;
        let recently = format!("SELECT id FROM (SELECT r.id AS id {last})");
        self.members(out, &recently, &values)?;
        self.platforms(out, &format!("SELECT id FROM (SELECT r.id AS id {unpublished}) UNION {recently}"), &values)
    }

    /// The five releases of each of `projects` that changed last.
    pub fn browse_recent_releases(&self, out: &mut Snapshot<'_>, projects: &[i64]) -> Written {
        self.every(
            out,
            tag::LISTED,
            &format!(
                "WITH ranked AS (SELECT id, ROW_NUMBER() OVER (PARTITION BY project_id ORDER BY updated_at DESC) AS place FROM releases
                     WHERE project_id IN (SELECT value FROM json_each(?1)))
                 SELECT {RELEASE} {FROM} JOIN ranked ON ranked.id = r.id WHERE ranked.place <= 5 ORDER BY r.project_id ASC, r.updated_at DESC"
            ),
            [list(projects)],
        )
    }

    /// The releases of a project that can still be given assets, by title.
    pub fn browse_targets(&self, out: &mut Snapshot<'_>, project: i64) -> Written {
        self.every(
            out,
            tag::TARGET,
            &format!(
                "SELECT r.id, r.title, p.status {FROM} WHERE r.project_id = ?1 AND r.archived_at IS NULL AND r.published_date IS NULL
                 ORDER BY r.title COLLATE NOCASE ASC, r.id ASC"
            ),
            [project],
        )
    }

    /// Those of `assets` that exist, with their project and whether each is
    /// present.
    pub fn browse_asset_states(&self, out: &mut Snapshot<'_>, assets: &[i64]) -> Written {
        self.every(
            out,
            tag::STATE,
            "SELECT id, project_id, is_present FROM assets WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id",
            [list(assets)],
        )
    }

    /// The releases whose day is from `from` until before `until`, of
    /// `projects` and `types` if any are named, with where their platforms
    /// stand and their projects' main images.
    pub fn browse_calendar(&self, out: &mut Snapshot<'_>, from: &str, until: &str, projects: &[i64], types: &[String]) -> Written {
        let mut conditions = Conditions::default();
        let days = [Value::Text(from.to_owned()), Value::Text(until.to_owned())];
        conditions.with(format!("r.archived_at IS NULL AND {DAY} >= ? AND {DAY} < ?"), days);
        if !projects.is_empty() {
            conditions.with("r.project_id IN (SELECT value FROM json_each(?))", [list(projects)]);
        }
        if !types.is_empty() {
            conditions.with("p.project_type IN (SELECT value FROM json_each(?))", [list(types)]);
        }
        let within = format!("{FROM} WHERE {}", conditions.sql());
        self.every(
            out,
            tag::LISTED,
            &format!(
                "SELECT r.id, r.project_id, p.title, p.status, p.archived_at, r.title, r.notes, r.planned_date, r.planned_time, r.published_date
                 {within} ORDER BY {DAY} ASC, (NULLIF(r.planned_time, '') IS NULL) ASC, NULLIF(r.planned_time, '') ASC, r.id ASC"
            ),
            params_from_iter(conditions.params()),
        )?;
        let values: Vec<Value> = conditions.params().cloned().collect();
        self.platforms(out, &format!("SELECT r.id {within}"), &values)?;
        self.every(
            out,
            tag::COVER,
            &format!(
                "SELECT i.project_id, i.asset_id, i.provenance, {SLIDE_COLUMNS} FROM project_primary_images i
                 LEFT JOIN assets a ON a.id = i.asset_id WHERE i.project_id IN (SELECT r.project_id {within})"
            ),
            params_from_iter(conditions.params()),
        )
    }

    /// Everything the Dashboard shows, one snapshot: how many releases are
    /// due when, those due with their group, those without a date, the last
    /// published and the `retained`; what the days of the strip have and the
    /// next days without a release; the projects last changed; and of every
    /// project told of, its summary and what is next of it.
    pub fn browse_release_dashboard(&self, out: &mut Snapshot<'_>, days: &Days) -> Written {
        let Days { today, week_end, tomorrow, strip, later, undated, published, open_days, projects, retained } = days;
        let text = |text: &String| Value::Text(text.clone());
        // ?1 to ?7 in every statement below that names them.
        let values = [
            text(today),
            text(week_end),
            Value::Integer(*later),
            Value::Integer(*undated),
            Value::Integer(*published),
            list(retained),
            Value::Integer(*projects),
        ];
        let active = browsing::ACTIVE_PROJECT;
        self.asked(
            out,
            tag::TOTALS,
            &format!(
                "SELECT COALESCE(SUM(r.planned_date < ?1), 0), COALESCE(SUM(r.planned_date = ?1), 0),
                        COALESCE(SUM(r.planned_date > ?1 AND r.planned_date <= ?2), 0), COALESCE(SUM(r.planned_date > ?2), 0),
                        COALESCE(SUM(r.planned_date IS NULL), 0) {FROM} WHERE {DUE}"
            ),
            &values,
        )?;
        let group = "CASE WHEN r.planned_date < ?1 THEN 'overdue' WHEN r.planned_date = ?1 THEN 'today'
             WHEN r.planned_date <= ?2 THEN 'next7' ELSE 'later' END";
        // Only what is due after the week is cut off.
        let due = format!(
            "SELECT id FROM (SELECT r.id AS id, r.planned_date > ?2 AS far,
                 ROW_NUMBER() OVER (PARTITION BY r.planned_date > ?2 ORDER BY {DUE_ORDER}) AS place
                 {FROM} WHERE {DUE} AND r.planned_date IS NOT NULL) WHERE NOT far OR place <= ?3"
        );
        const OLDEST: &str = "r.created_at ASC, r.id ASC";
        const LATEST: &str = "r.published_date DESC, r.updated_at DESC, r.id DESC";
        let without = format!("SELECT r.id AS id {FROM} WHERE {DUE} AND r.planned_date IS NULL ORDER BY {OLDEST} LIMIT ?4");
        let last = format!(
            "SELECT r.id AS id {FROM} WHERE r.archived_at IS NULL AND r.published_date IS NOT NULL AND {active} ORDER BY {LATEST} LIMIT ?5"
        );
        let kept = format!("SELECT r.id AS id {FROM} WHERE {DUE} AND r.id IN (SELECT value FROM json_each(?6))");
        for (group, ids, order) in
            [(group, &due, DUE_ORDER), ("'undated'", &without, OLDEST), ("'published'", &last, LATEST), ("'retained'", &kept, "r.id ASC")]
        {
            let shown = format!("SELECT {}, {group} {FROM} WHERE r.id IN ({ids}) ORDER BY {order}", listed());
            self.asked(out, tag::LISTED, &shown, &values)?;
        }
        self.every(
            out,
            tag::DAY,
            &format!(
                "SELECT day, SUM(published_date IS NULL AND day < ?3), SUM(published_date IS NULL AND day >= ?3), SUM(published_date IS NOT NULL)
                 FROM (SELECT {DAY} AS day, r.published_date {FROM} WHERE r.archived_at IS NULL AND {active})
                 WHERE day >= ?1 AND day < ?2 GROUP BY day ORDER BY day ASC"
            ),
            [&strip.0, &strip.1, today],
        )?;
        // Of the first (taken + wanted) days at most `taken` can be taken, so
        // these hold as many open ones as are wanted.
        self.every(
            out,
            tag::OPEN_DAY,
            &format!(
                "WITH RECURSIVE taken(day) AS (SELECT DISTINCT {DAY} {FROM} WHERE r.archived_at IS NULL AND {active} AND {DAY} >= ?1),
                 candidate(day, place) AS (SELECT date(?1), 0 UNION ALL SELECT date(day, '+1 day'), place + 1 FROM candidate
                     WHERE place + 1 < (SELECT COUNT(*) FROM taken) + ?2)
                 SELECT day FROM candidate WHERE day NOT IN (SELECT day FROM taken) ORDER BY day ASC LIMIT ?2"
            ),
            params![tomorrow, open_days],
        )?;
        // Every release told, for where its platforms stand and its project.
        let told = [&due, &without, &last, &kept].map(|ids| format!("SELECT id FROM ({ids})")).join(" UNION ");
        self.platforms(out, &told, &values)?;
        self.overview(out, *projects)?;
        let of = format!(
            "SELECT project_id AS id FROM releases WHERE id IN ({told})
             UNION SELECT id FROM (SELECT p.id AS id FROM projects p WHERE {active} ORDER BY p.updated_at DESC, p.id DESC LIMIT ?7)"
        );
        self.summaries(out, &of, &values)?;
        self.asked(
            out,
            tag::NEXT,
            &format!(
                "WITH asked AS ({of}),
                 next AS (SELECT r.project_id, r.id, r.title, r.planned_date, NULLIF(r.planned_time, '') AS planned_time,
                     ROW_NUMBER() OVER (PARTITION BY r.project_id ORDER BY {DUE_ORDER}) AS place
                     {FROM} WHERE r.project_id IN (SELECT id FROM asked) AND {DUE} AND r.planned_date IS NOT NULL)
                 SELECT asked.id, next.id, next.title, next.planned_date, next.planned_time,
                     (SELECT COUNT(*) {FROM} WHERE r.project_id = asked.id AND {DUE} AND r.planned_date IS NULL),
                     (SELECT MAX(r.published_date) {FROM} WHERE r.project_id = asked.id AND r.archived_at IS NULL AND {active})
                 FROM asked LEFT JOIN next ON next.project_id = asked.id AND next.place = 1 ORDER BY asked.id ASC"
            ),
            &values,
        )
    }
}

#[cfg(test)]
mod tests;

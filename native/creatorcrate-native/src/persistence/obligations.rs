//! The bounded discovery of unsettled native operations, for the session's
//! automatic recovery (`crate::recovery::automatic`): read-only, a page at a
//! time over every project, with the facts of each operation's project that
//! say whether anything may act on it. It names what to look at and is never
//! authority: whoever acts takes the operation's ownership and reads its
//! records again.

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::records::OperationId;
use super::{PersistenceError, Store};

/// Where a page begins: after this project and record row. The order is that
/// of the unsettled operations' own index, so a page reads its rows alone,
/// however many there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    project: i64,
    row: i64,
}

impl Position {
    pub const START: Position = Position { project: 0, row: 0 };

    #[cfg(test)]
    pub(crate) fn at(project: i64, row: i64) -> Position {
        Position { project, row }
    }

    #[cfg(test)]
    pub(crate) fn parts(self) -> (i64, i64) {
        (self.project, self.row)
    }
}

/// What the application records of one project, as far as acting on its
/// storage without a client depends on it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProjectStanding {
    /// `None` for a project without a stored directory, or no longer there.
    pub directory: Option<String>,
    pub archived: bool,
    /// The token of its directory's ownership, once that is established.
    pub owner: Option<String>,
}

/// One unsettled operation of a project, without its evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Obligation {
    pub id: OperationId,
    pub project: i64,
    pub standing: ProjectStanding,
    /// Whether it is an adopted legacy record.
    pub adopted: bool,
    pub label: String,
    pub phase: String,
    pub round: u32,
    pub updated_at: i64,
    /// Where a page after this operation begins.
    pub position: Position,
}

/// A page of [`Store::obligations`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// Those of the store's generation and the root asked for. Others were
    /// read but are left out: nothing acts on them.
    pub obligations: Vec<Obligation>,
    /// Where the next page begins, or `None` after the last.
    pub next: Option<Position>,
}

const STANDING: &str = "p.project_dir, coalesce(p.archived_at IS NOT NULL OR p.status = 'archived', 0),
    CASE WHEN w.state = 'bound' THEN w.token END";

fn standing(row: &Row<'_>, at: usize) -> rusqlite::Result<ProjectStanding> {
    Ok(ProjectStanding {
        directory: row.get(at)?,
        archived: row.get(at + 1)?,
        owner: row.get(at + 2)?,
    })
}

impl Store {
    /// At most `limit` unsettled operations of projects after `after`,
    /// looking at no more than `limit` records.
    pub fn obligations(&self, root_label: &str, after: Position, limit: u32) -> Result<Page, PersistenceError> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT o.project_id, o.rowid, o.generation = ?1 AND o.root_label = ?2, o.operation_id,
                    o.origin = 'legacy', o.label, o.phase, o.registration_round, o.updated_at, {STANDING}
             FROM native_operations AS o INDEXED BY native_operations_unsettled
             LEFT JOIN projects AS p ON p.id = o.project_id
             LEFT JOIN project_directory_ownership AS w ON w.project_id = o.project_id
             WHERE o.phase <> 'settled' AND (o.project_id, o.rowid) > (?3, ?4)
             ORDER BY o.project_id, o.rowid LIMIT ?5"
        ))?;
        let mut rows = statement.query(params![self.generation(), root_label, after.project, after.row, limit])?;
        let mut page = Page::default();
        let mut read = 0;
        while let Some(row) = rows.next()? {
            read += 1;
            let position = Position { project: row.get(0)?, row: row.get(1)? };
            page.next = Some(position);
            let id = row.get_ref(3)?.as_str().ok().and_then(OperationId::parse);
            let (true, Some(id)) = (row.get(2)?, id) else { continue };
            page.obligations.push(Obligation {
                id,
                project: position.project,
                standing: standing(row, 9)?,
                adopted: row.get(4)?,
                label: row.get(5)?,
                phase: row.get(6)?,
                round: row.get(7)?,
                updated_at: row.get(8)?,
                position,
            });
        }
        if read < limit {
            page.next = None;
        }
        Ok(page)
    }

    /// The standing of project `id` now; the default for one that is gone.
    pub fn project_standing(&self, id: i64) -> Result<ProjectStanding, PersistenceError> {
        Ok(read_standing(&self.conn, id)?.unwrap_or_default())
    }
}

/// The standing of project `id` now, `None` for one that is gone.
pub(super) fn read_standing(conn: &Connection, id: i64) -> Result<Option<ProjectStanding>, PersistenceError> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {STANDING} FROM projects AS p
                 LEFT JOIN project_directory_ownership AS w ON w.project_id = p.id WHERE p.id = ?1"
            ),
            [id],
            |row| standing(row, 0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::persistence::tests::GENERATION;

    fn database(rows: &str) -> (Scratch, Store) {
        let scratch = Scratch::new();
        let schema = include_str!("../../schema/effects.sql");
        let path = crate::persistence::tests::database(&scratch, "app.db", Some(schema));
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, project_dir TEXT, archived_at TEXT, status TEXT NOT NULL DEFAULT 'tbd');
             CREATE TABLE project_directory_ownership (project_id INTEGER PRIMARY KEY, token TEXT NOT NULL, state TEXT NOT NULL);
             {rows}"
        ))
        .unwrap();
        drop(conn);
        let store = Store::open_expecting(&path, GENERATION).unwrap();
        (scratch, store)
    }

    fn operation(n: u32, project: i64, generation: &str, root: &str, phase: &str) -> String {
        let outcome = if phase == "settled" { "'resolved'" } else { "NULL" };
        format!(
            "INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, outcome,
                 created_at, updated_at, origin, legacy)
             VALUES ('{n:032x}', '{generation}', 'legacy', {project}, '{root}', 'd', '{phase}', {outcome}, 1, 1, 'legacy', '{{}}');"
        )
    }

    #[test]
    fn pages_visit_every_unsettled_operation_once_and_name_only_the_generations_own() {
        let other = "f".repeat(32);
        let mut rows = String::from(
            "INSERT INTO projects VALUES (1, '1-a', NULL, 'tbd'), (2, '2-b', '2026', 'tbd'), (3, '3-c', NULL, 'archived');
             INSERT INTO project_directory_ownership VALUES (1, 't1', 'bound'), (2, 't2', 'bound'), (3, 't3', 'pending');",
        );
        for n in 0..30u32 {
            // Interleaved, so the order is the index's, not the insertion's.
            let project = i64::from(n % 3) + 1;
            rows += &operation(n, project, GENERATION, "projects", "attention");
        }
        rows += &operation(100, 1, &other, "projects", "attention");
        rows += &operation(101, 1, GENERATION, "elsewhere", "attention");
        rows += &operation(102, 1, GENERATION, "projects", "settled");
        let (_dir, store) = database(&rows);
        let (mut seen, mut after, mut pages) = (Vec::new(), Position::START, 0);
        loop {
            let page = store.obligations("projects", after, 7).unwrap();
            pages += 1;
            assert!(page.obligations.len() <= 7);
            seen.extend(page.obligations);
            match page.next {
                Some(next) => after = next,
                None => break,
            }
        }
        assert_eq!((seen.len(), pages), (30, 5));
        let mut ids: Vec<_> = seen.iter().map(|o| o.id.as_str().to_owned()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 30, "each once");
        assert!(seen.windows(2).all(|pair| pair[0].project <= pair[1].project));
        let of = |project| seen.iter().find(|o| o.project == project).unwrap().standing.clone();
        assert_eq!(of(1), ProjectStanding { directory: Some("1-a".into()), archived: false, owner: Some("t1".into()) });
        assert!(of(2).archived && of(3).archived);
        assert_eq!(of(3).owner, None, "an ownership not yet established is none");
        assert_eq!(store.project_standing(1).unwrap(), of(1));
        assert_eq!(store.project_standing(9).unwrap(), ProjectStanding::default());
        assert!(store.obligations("projects", Position::at(1, i64::MAX), 64).unwrap().obligations.iter().all(|o| o.project > 1));
    }

    /// A page costs its own rows, not the backlog's: it walks the unsettled
    /// index in its order and sorts nothing.
    #[test]
    fn a_page_is_read_in_index_order_without_sorting() {
        let (_dir, store) = database("");
        let mut statement = store
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT o.rowid FROM native_operations AS o INDEXED BY native_operations_unsettled
                 WHERE o.phase <> 'settled' AND (o.project_id, o.rowid) > (1, 1) ORDER BY o.project_id, o.rowid LIMIT 5",
            )
            .unwrap();
        let plan: Vec<String> = statement.query_map([], |row| row.get(3)).unwrap().map(Result::unwrap).collect();
        assert!(plan.iter().any(|step| step.contains("SEARCH") && step.contains("native_operations_unsettled")), "{plan:?}");
        assert!(!plan.iter().any(|step| step.contains("TEMP B-TREE")), "{plan:?}");
    }
}

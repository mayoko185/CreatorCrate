//! Native effect write adapter for the mixed-process SQLite qualification.
//!
//! Not an operator interface. It opens the application database through the
//! real [`Store`] for one expected generation and performs one short
//! generation-guarded transaction per input line, so a separate Node.js
//! process can drive Rust writes against the database it also writes, and
//! observe contention, atomicity and closure from outside this process.
//!
//! Input lines are `write <operation-id> <items>`, which records one
//! operation and its items, and `abort <operation-id> <items>`, which issues
//! the same statements and then fails, so the whole transaction must roll
//! back. The registration-round commands (see [`registration_command`]) drive
//! the real issue and settlement of registration rounds, so the Node.js
//! registration transaction can be qualified against them across processes
//! and restarts, and `transfer` adopts a disposable database's frozen legacy
//! cohort, so native recovery can be qualified against adopted records. Each
//! line is answered with one JSON line on stdout. At end of input the store is
//! closed and the closure reported before the process exits.

use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::time::Instant;

use rusqlite::ErrorCode;
use serde_json::{Value, json};

use crate::persistence::records::{
    Effect, ItemOutcome, ItemState, NewItem, NewOperation, OperationId, Phase,
};
use crate::persistence::registration::{RegistrationRequest, RoundSettlement};
use crate::persistence::{PersistenceError, Store};
use crate::recovery::legacy::{self, Disposition};

/// Bounds one transaction, like the effect records of a real operation.
const MAX_ITEMS: u32 = 64;

fn reply(out: &mut impl io::Write, value: &Value) -> io::Result<()> {
    writeln!(out, "{value}")?;
    out.flush()
}

fn failure(error: &PersistenceError) -> Value {
    let (kind, code) = match error {
        PersistenceError::GenerationMismatch => ("generation_mismatch", None),
        PersistenceError::Conflict(_) => ("conflict", None),
        PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(failure, _)) => (
            if failure.code == ErrorCode::DatabaseBusy {
                "busy"
            } else {
                "sqlite"
            },
            Some(failure.extended_code),
        ),
        _ => ("refused", None),
    };
    json!({ "ok": false, "error": kind, "code": code, "detail": error.to_string() })
}

fn record(store: &mut Store, id: &OperationId, items: u32, abort: bool) -> Value {
    let started = Instant::now();
    let result = store.write(|w| {
        w.insert_operation(&NewOperation {
            id: id.clone(),
            label: "Qualification".to_owned(),
            project_id: None,
            root_label: "qualification".to_owned(),
            private_dir: format!("op-{}", id.as_str()),
            registration_context: None,
        })?;
        for ordinal in 0..items {
            w.insert_item(
                id,
                &NewItem {
                    ordinal,
                    effect: Effect::Publish,
                    path: format!("qualification/{}/{ordinal}", id.as_str()),
                    source_path: None,
                    registration_context: None,
                },
            )?;
        }
        if abort {
            return Err(PersistenceError::Conflict(format!(
                "aborted after {items} item(s)"
            )));
        }
        Ok(())
    });
    let mut value = match result {
        Ok(()) => json!({ "ok": true }),
        Err(error) => failure(&error),
    };
    value["ms"] = json!(started.elapsed().as_millis() as u64);
    value
}

fn command(line: &str) -> Option<(bool, OperationId, u32)> {
    let mut words = line.split_ascii_whitespace();
    let abort = match words.next()? {
        "write" => false,
        "abort" => true,
        _ => return None,
    };
    let id = OperationId::parse(words.next()?)?;
    let items = words
        .next()?
        .parse::<u32>()
        .ok()
        .filter(|n| *n <= MAX_ITEMS)?;
    words.next().is_none().then_some((abort, id, items))
}

fn outcome<T>(result: Result<T, PersistenceError>, ok: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(value) => {
            let mut value = ok(value);
            value["ok"] = json!(true);
            value
        }
        Err(error) => failure(&error),
    }
}

fn item_state(text: &str) -> Option<ItemState> {
    Some(match text {
        "planned" => ItemState::Planned,
        "applied" => ItemState::Applied,
        "not_applied" => ItemState::NotApplied,
        "uncertain" => ItemState::Uncertain,
        _ => return None,
    })
}

fn optional_text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// Records an `executing` operation whose items already have the given
/// physical outcomes, as the job engine will once it records real effects.
/// `spec` is `{"context": ..., "items": [{"state", "path", "context"}]}`.
fn seed(store: &mut Store, id: &OperationId, project_id: i64, spec: &Value) -> Option<Value> {
    let items = spec.get("items")?.as_array()?;
    if items.is_empty() || items.len() > MAX_ITEMS as usize {
        return None;
    }
    let items = items
        .iter()
        .map(|item| {
            Some((
                item_state(item.get("state")?.as_str()?)?,
                item.get("path")?.as_str()?.to_owned(),
                item.get("context").and_then(optional_text),
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(outcome(
        store.write(|w| {
            w.insert_operation(&NewOperation {
                id: id.clone(),
                label: "Registration qualification".to_owned(),
                project_id: Some(project_id),
                root_label: "projects".to_owned(),
                private_dir: format!("op-{}", id.as_str()),
                registration_context: spec.get("context").and_then(optional_text),
            })?;
            w.advance(id, Phase::Preparing, Phase::Executing)?;
            for (ordinal, (state, path, context)) in (0u32..).zip(&items) {
                w.insert_item(
                    id,
                    &NewItem {
                        ordinal,
                        effect: Effect::Publish,
                        path: path.clone(),
                        source_path: None,
                        registration_context: context.clone(),
                    },
                )?;
                if *state != ItemState::Planned {
                    w.record_item(id, ordinal, &physical(*state))?;
                }
            }
            Ok(())
        }),
        |()| json!({}),
    ))
}

fn physical(state: ItemState) -> ItemOutcome {
    ItemOutcome {
        state,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending: true,
        detail: None,
    }
}

fn show(store: &Store, id: &OperationId) -> Value {
    let read = store
        .operation(id)
        .and_then(|op| Ok((op, store.items(id)?)));
    outcome(read, |(op, items)| match op {
        None => json!({ "exists": false }),
        Some(op) => json!({
            "exists": true,
            "phase": op.phase.as_str(),
            "round": op.registration_round,
            "permit_token": op.permit_token,
            "items": items.iter().map(|item| json!({
                "ordinal": item.ordinal,
                "state": item.state.as_str(),
                "pending": item.pending,
                "registered_round": item.registered_round,
            })).collect::<Vec<_>>(),
        }),
    })
}

/// The registration-round commands: `seed <op> <project-id> <json>`,
/// `resolve <op> <ordinal> <state>`, `issue <op>`, `settle <op> <round>
/// <executing|cleanup|attention> [refused]`, `registering` and `show <op>`;
/// and `transfer <root-label> <frozen-at>`, the legacy cohort adoption.
fn registration_command(store: &mut Store, line: &str) -> Option<Value> {
    if let Some(rest) = line.strip_prefix("seed ") {
        let mut parts = rest.splitn(3, ' ');
        let id = OperationId::parse(parts.next()?)?;
        let project_id = parts.next()?.parse::<i64>().ok()?;
        let spec: Value = serde_json::from_str(parts.next()?).ok()?;
        return seed(store, &id, project_id, &spec);
    }
    let words: Vec<&str> = line.split_ascii_whitespace().collect();
    match words.as_slice() {
        ["transfer", root_label, frozen_at] => Some(outcome(
            legacy::transfer(store, root_label, frozen_at),
            |transfer| {
                json!({ "adopted": transfer.adopted.iter().map(|adopted| json!({
                    "operation_id": adopted.operation_id.as_str(),
                    "legacy": adopted.legacy,
                    "disposition": match adopted.disposition {
                        Disposition::ResolvedHistory => "resolved_history",
                        Disposition::Obsolete => "obsolete",
                        Disposition::AcceptanceRequired => "acceptance_required",
                        Disposition::Active => "active",
                    },
                })).collect::<Vec<_>>() })
            },
        )),
        ["registering"] => Some(outcome(
            store.registering(),
            |requests| json!({ "requests": requests.iter().map(RegistrationRequest::to_json).collect::<Vec<_>>() }),
        )),
        ["show", id] => Some(show(store, &OperationId::parse(id)?)),
        ["issue", id] => {
            let id = OperationId::parse(id)?;
            Some(outcome(
                store.write(|w| w.issue_registration(&id)),
                |request| json!({ "request": request.as_ref().map(RegistrationRequest::to_json) }),
            ))
        }
        ["resolve", id, ordinal, state] => {
            let id = OperationId::parse(id)?;
            let (ordinal, state) = (ordinal.parse::<u32>().ok()?, item_state(state)?);
            Some(outcome(
                store.write(|w| w.record_item(&id, ordinal, &physical(state))),
                |()| json!({}),
            ))
        }
        ["settle", id, round, next, rest @ ..] if rest.len() <= 1 => {
            let id = OperationId::parse(id)?;
            let round = round.parse::<u32>().ok()?;
            let next = match *next {
                "executing" => Phase::Executing,
                "cleanup" => Phase::Cleanup,
                "attention" => Phase::Attention,
                _ => return None,
            };
            let refused = match rest {
                [] => false,
                ["refused"] => true,
                _ => return None,
            };
            Some(outcome(
                store.write(|w| w.settle_registration(&id, round, next, refused)),
                |settlement| match settlement {
                    RoundSettlement::Committed { reply } => {
                        json!({ "settlement": "committed", "reply": reply })
                    }
                    RoundSettlement::Uncommitted => json!({ "settlement": "uncommitted" }),
                },
            ))
        }
        _ => None,
    }
}

pub fn writer(
    database: &Path,
    generation: &str,
    input: &mut impl Read,
    out: &mut impl io::Write,
) -> io::Result<u8> {
    let mut store = match Store::open_expecting(database, generation) {
        Ok(store) => store,
        Err(error) => {
            reply(
                out,
                &json!({ "opened": false, "detail": error.to_string() }),
            )?;
            return Ok(1);
        }
    };
    reply(
        out,
        &json!({
            "opened": true,
            "generation": store.generation(),
            "sqlite": rusqlite::version(),
            "pid": std::process::id(),
        }),
    )?;
    for line in BufReader::new(input).lines() {
        let line = line?;
        let value = match command(&line) {
            Some((abort, id, items)) => record(&mut store, &id, items, abort),
            None => registration_command(&mut store, &line)
                .unwrap_or_else(|| json!({ "ok": false, "error": "malformed" })),
        };
        reply(out, &value)?;
    }
    match store.close() {
        Ok(()) => {
            reply(out, &json!({ "closed": true }))?;
            Ok(0)
        }
        Err(error) => {
            reply(
                out,
                &json!({ "closed": false, "detail": error.to_string() }),
            )?;
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::persistence::tests::{GENERATION, database};

    const SCHEMA: &str = include_str!("../schema/effects.sql");

    fn run(path: &Path, generation: &str, input: &str) -> (u8, Vec<Value>) {
        let mut out = Vec::new();
        let code = writer(path, generation, &mut input.as_bytes(), &mut out).unwrap();
        let lines = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (code, lines)
    }

    #[test]
    fn writes_commit_whole_and_aborts_leave_nothing() {
        let scratch = Scratch::new();
        let path = database(&scratch, "app.db", Some(SCHEMA));
        let (one, two) = (format!("{:032x}", 1), format!("{:032x}", 2));
        let (code, lines) = run(
            &path,
            GENERATION,
            &format!("write {one} 3\nabort {two} 2\nwrite {two}\nwrite {one} 1\n"),
        );
        assert_eq!(code, 0);
        assert_eq!(lines[0]["opened"], true);
        assert_eq!(lines[0]["generation"], GENERATION);
        assert_eq!(lines[1]["ok"], true);
        assert_eq!(lines[2]["error"], "conflict");
        assert_eq!(lines[3]["error"], "malformed");
        // A duplicate operation is a constraint failure, refused whole.
        assert_eq!(lines[4]["error"], "sqlite");
        assert_eq!(lines[5]["closed"], true);
        assert_eq!(lines.len(), 6);

        let conn = Connection::open(&path).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(count("SELECT count(*) FROM native_operations"), 1);
        assert_eq!(count("SELECT count(*) FROM native_operation_items"), 3);
    }

    #[test]
    fn refuses_a_database_of_another_generation_before_any_write() {
        let scratch = Scratch::new();
        let path = database(&scratch, "app.db", Some(SCHEMA));
        let (code, lines) = run(
            &path,
            "fedcba9876543210fedcba9876543210",
            &format!("write {:032x} 1\n", 1),
        );
        assert_eq!(code, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["opened"], false);
    }
}

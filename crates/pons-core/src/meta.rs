//! The metadata store: lanes, intents, provenance and landings, in SQLite at
//! `.pons/pons.db`.
//!
//! File contents, trees and commits live in the engine's store. This database
//! holds only what git has no place for, keyed by change id.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::runs::{AgentRunRecord, RunUsage};
use crate::scope::{Approval, LaneScope};
use crate::{
    Actor, ActorKind, CheckResult, HandoffNote, Landing, Lane, LaneStatus, Provenance, QueueEntry,
    QueueStatus,
};

/// Each entry upgrades the schema by one version. Never edit an entry that has
/// shipped; append a new one.
const MIGRATIONS: &[&str] = &[
    // v1
    "CREATE TABLE lanes (
        name        TEXT PRIMARY KEY,
        path        TEXT NOT NULL,
        change_id   TEXT NOT NULL,
        intent      TEXT NOT NULL,
        actor_kind  TEXT NOT NULL,
        actor_name  TEXT NOT NULL,
        actor_model TEXT,
        thread      TEXT,
        status      TEXT NOT NULL,
        created_at  INTEGER NOT NULL
    );
    CREATE TABLE landings (
        id          INTEGER PRIMARY KEY,
        change_id   TEXT NOT NULL,
        lane        TEXT NOT NULL,
        commit_id   TEXT NOT NULL,
        intent      TEXT NOT NULL,
        actor_kind  TEXT NOT NULL,
        actor_name  TEXT NOT NULL,
        actor_model TEXT,
        thread      TEXT,
        landed_at   INTEGER NOT NULL
    );
    CREATE INDEX landings_change ON landings(change_id);
    CREATE INDEX landings_commit ON landings(commit_id);",
    // v2: check results (testing agents and commands)
    "CREATE TABLE checks (
        id          INTEGER PRIMARY KEY,
        lane        TEXT NOT NULL,
        change_id   TEXT NOT NULL,
        commit_id   TEXT NOT NULL,
        tree_id     TEXT NOT NULL,
        parent_id   TEXT NOT NULL,
        name        TEXT NOT NULL,
        kind        TEXT NOT NULL,
        status      TEXT NOT NULL,
        summary     TEXT NOT NULL,
        output      TEXT NOT NULL,
        tester      TEXT NOT NULL,
        duration_ms INTEGER NOT NULL,
        created_at  INTEGER NOT NULL
    );
    CREATE INDEX checks_tree ON checks(tree_id, parent_id);
    CREATE INDEX checks_change ON checks(change_id);",
    // v3: lane scopes (paths a lane may change; exclusive ones are locks) and
    // human approvals of changes to protected paths
    "CREATE TABLE lane_scopes (
        lane        TEXT PRIMARY KEY,
        globs       TEXT NOT NULL,
        exclusive   INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    );
    CREATE TABLE approvals (
        id          INTEGER PRIMARY KEY,
        lane        TEXT NOT NULL,
        change_id   TEXT NOT NULL,
        commit_id   TEXT NOT NULL,
        tree_id     TEXT NOT NULL,
        parent_id   TEXT NOT NULL,
        actor_kind  TEXT NOT NULL,
        actor_name  TEXT NOT NULL,
        files       TEXT NOT NULL,
        created_at  INTEGER NOT NULL
    );
    CREATE INDEX approvals_tree ON approvals(tree_id, parent_id);",
    // v4: handoff notes and the landing queue (idempotent; see V4_TABLES).
    V4_TABLES,
    // v5: agent runs (cost per lane), keyed on the change they worked on
    // (idempotent; see V5_TABLES).
    V5_TABLES,
    // v6: issues, synced with GitHub Issues, and their links to lanes and
    // landings (idempotent; see V6_TABLES).
    V6_TABLES,
];

/// Schema v4. Also run on every open (it only creates what's missing), so a
/// database that reached v4 through a differently ordered merge still has
/// these tables.
const V4_TABLES: &str = "CREATE TABLE IF NOT EXISTS notes (
        lane        TEXT PRIMARY KEY,
        text        TEXT NOT NULL,
        actor       TEXT NOT NULL,
        change_id   TEXT NOT NULL,
        updated_at  INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS queue (
        lane        TEXT PRIMARY KEY,
        position    INTEGER NOT NULL,
        status      TEXT NOT NULL,
        reason      TEXT,
        added_at    INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    );";

/// Schema v5. Like [`V4_TABLES`], also run on every open.
const V5_TABLES: &str = "CREATE TABLE IF NOT EXISTS agent_runs (
        id                 TEXT PRIMARY KEY,
        lane               TEXT NOT NULL,
        change_id          TEXT NOT NULL,
        agent              TEXT NOT NULL,
        model              TEXT,
        kind               TEXT NOT NULL,
        task               TEXT NOT NULL,
        started_at         INTEGER NOT NULL,
        ended_at           INTEGER,
        duration_ms        INTEGER,
        exit_code          INTEGER,
        input_tokens       INTEGER,
        output_tokens      INTEGER,
        cache_read_tokens  INTEGER,
        cache_write_tokens INTEGER,
        cost_usd           REAL,
        num_turns          INTEGER
    );
    CREATE INDEX IF NOT EXISTS agent_runs_change ON agent_runs(change_id);
    CREATE INDEX IF NOT EXISTS agent_runs_started ON agent_runs(started_at);";

/// Schema v6. Like [`V4_TABLES`], also run on every open.
const V6_TABLES: &str = "CREATE TABLE IF NOT EXISTS issues (
        id          INTEGER PRIMARY KEY,
        number      INTEGER UNIQUE,
        url         TEXT,
        title       TEXT NOT NULL,
        body        TEXT NOT NULL,
        state       TEXT NOT NULL,
        labels      TEXT NOT NULL,
        milestone   TEXT,
        assignee    TEXT,
        author      TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL,
        field_times TEXT NOT NULL,
        base        TEXT
    );
    CREATE TABLE IF NOT EXISTS issue_comments (
        id          INTEGER PRIMARY KEY,
        issue_id    INTEGER NOT NULL,
        url         TEXT UNIQUE,
        author      TEXT NOT NULL,
        body        TEXT NOT NULL,
        created_at  INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS issue_comments_issue ON issue_comments(issue_id);
    CREATE TABLE IF NOT EXISTS lane_issues (
        lane        TEXT PRIMARY KEY,
        issue_id    INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS landing_issues (
        change_id   TEXT PRIMARY KEY,
        issue_id    INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS issue_sync (
        key         TEXT PRIMARY KEY,
        value       TEXT NOT NULL
    );";

#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    #[error("metadata database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error(
        "metadata database is at schema v{found}, newer than this pons (v{supported}); upgrade pons"
    )]
    TooNew { found: usize, supported: usize },
    #[error("corrupt metadata: {0}")]
    Corrupt(String),
}

pub struct MetaStore {
    pub(crate) conn: Connection,
}

impl MetaStore {
    pub fn open(path: &Path) -> Result<Self, MetaError> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<(), MetaError> {
        let current: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        let current = usize::try_from(current)
            .map_err(|_| MetaError::Corrupt(format!("negative schema version {current}")))?;
        if current > MIGRATIONS.len() {
            return Err(MetaError::TooNew {
                found: current,
                supported: MIGRATIONS.len(),
            });
        }
        for (index, sql) in MIGRATIONS.iter().enumerate().skip(current) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (index + 1) as i64)?;
            tx.commit()?;
        }
        if MIGRATIONS.len() >= 4 {
            self.conn.execute_batch(V4_TABLES)?;
        }
        if MIGRATIONS.len() >= 5 {
            self.conn.execute_batch(V5_TABLES)?;
        }
        if MIGRATIONS.len() >= 6 {
            self.conn.execute_batch(V6_TABLES)?;
        }
        Ok(())
    }

    pub fn insert_lane(&self, lane: &Lane) -> Result<(), MetaError> {
        let p = &lane.provenance;
        self.conn.execute(
            "INSERT INTO lanes (name, path, change_id, intent, actor_kind, actor_name,
                                actor_model, thread, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                lane.name,
                lane.path,
                lane.change_id,
                lane.intent,
                p.actor.kind.as_str(),
                p.actor.name,
                p.actor.model,
                p.thread,
                lane.status.as_str(),
                lane.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_lane(&self, name: &str) -> Result<Option<Lane>, MetaError> {
        let row = self
            .conn
            .query_row(
                "SELECT name, path, change_id, intent, actor_kind, actor_name, actor_model,
                        thread, status, created_at
                 FROM lanes WHERE name = ?1",
                params![name],
                lane_from_row,
            )
            .optional()?;
        row.transpose()
    }

    pub fn list_lanes(&self) -> Result<Vec<Lane>, MetaError> {
        let mut stmt = self.conn.prepare(
            "SELECT name, path, change_id, intent, actor_kind, actor_name, actor_model,
                    thread, status, created_at
             FROM lanes ORDER BY created_at, name",
        )?;
        let rows = stmt.query_map([], lane_from_row)?;
        let mut lanes = Vec::new();
        for row in rows {
            lanes.push(row??);
        }
        Ok(lanes)
    }

    /// Points a lane at a new change, e.g. after landing, when the lane
    /// continues with a fresh change.
    pub fn update_lane(
        &self,
        name: &str,
        change_id: &str,
        intent: &str,
        status: LaneStatus,
    ) -> Result<(), MetaError> {
        let updated = self.conn.execute(
            "UPDATE lanes SET change_id = ?2, intent = ?3, status = ?4 WHERE name = ?1",
            params![name, change_id, intent, status.as_str()],
        )?;
        if updated == 0 {
            return Err(MetaError::Corrupt(format!("lane {name:?} disappeared")));
        }
        Ok(())
    }

    pub fn delete_lane(&self, name: &str) -> Result<(), MetaError> {
        self.conn
            .execute("DELETE FROM lanes WHERE name = ?1", params![name])?;
        Ok(())
    }

    pub fn insert_landing(&self, landing: &Landing) -> Result<(), MetaError> {
        let p = &landing.provenance;
        self.conn.execute(
            "INSERT INTO landings (change_id, lane, commit_id, intent, actor_kind, actor_name,
                                   actor_model, thread, landed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                landing.change_id,
                landing.lane,
                landing.commit_id,
                landing.intent,
                p.actor.kind.as_str(),
                p.actor.name,
                p.actor.model,
                p.thread,
                landing.landed_at,
            ],
        )?;
        Ok(())
    }

    /// Read back one local landing without opening a writable store, running
    /// migrations or loading the intent and author into a checkpoint.
    pub fn recorded_landing(
        path: &Path,
        commit: &str,
        change: &str,
        lane: &str,
    ) -> Result<bool, MetaError> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM landings WHERE commit_id=?1 AND change_id=?2 AND lane=?3)",
            params![commit, change, lane],
            |r| r.get(0),
        )?)
    }

    /// The landing that produced a given trunk commit, if Pons landed it.
    pub fn landing_for_commit(&self, commit_id: &str) -> Result<Option<Landing>, MetaError> {
        let row = self
            .conn
            .query_row(
                "SELECT change_id, lane, commit_id, intent, actor_kind, actor_name, actor_model,
                        thread, landed_at
                 FROM landings WHERE commit_id = ?1 ORDER BY id DESC LIMIT 1",
                params![commit_id],
                landing_from_row,
            )
            .optional()?;
        row.transpose()
    }

    /// The most recent landing of a change, if Pons landed it.
    pub fn landing_for_change(&self, change_id: &str) -> Result<Option<Landing>, MetaError> {
        let row = self
            .conn
            .query_row(
                "SELECT change_id, lane, commit_id, intent, actor_kind, actor_name, actor_model,
                        thread, landed_at
                 FROM landings WHERE change_id = ?1 ORDER BY id DESC LIMIT 1",
                params![change_id],
                landing_from_row,
            )
            .optional()?;
        row.transpose()
    }

    /// When each lane last landed (unix seconds), by lane name.
    pub fn last_landed_at(&self) -> Result<std::collections::HashMap<String, i64>, MetaError> {
        let mut stmt = self
            .conn
            .prepare("SELECT lane, MAX(landed_at) FROM landings GROUP BY lane")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (lane, at) = row?;
            out.insert(lane, at);
        }
        Ok(out)
    }

    /// Forget a landing that was rolled back (its commit is no longer on trunk).
    pub fn delete_landing(&self, change_id: &str, commit_id: &str) -> Result<(), MetaError> {
        self.conn.execute(
            "DELETE FROM landings WHERE change_id = ?1 AND commit_id = ?2",
            params![change_id, commit_id],
        )?;
        Ok(())
    }

    pub fn recent_landings(&self, limit: usize) -> Result<Vec<Landing>, MetaError> {
        let mut stmt = self.conn.prepare(
            "SELECT change_id, lane, commit_id, intent, actor_kind, actor_name, actor_model,
                    thread, landed_at
             FROM landings ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], landing_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }
}

impl MetaStore {
    /// A landed commit was rebased (e.g. onto new commits from the remote).
    pub fn update_landing_commit(&self, old: &str, new: &str) -> Result<(), MetaError> {
        self.conn.execute(
            "UPDATE landings SET commit_id = ?2 WHERE commit_id = ?1",
            params![old, new],
        )?;
        Ok(())
    }

    pub fn insert_check(&self, check: &CheckResult) -> Result<(), MetaError> {
        self.conn.execute(
            "INSERT INTO checks (lane, change_id, commit_id, tree_id, parent_id, name, kind, status,
                                 summary, output, tester, duration_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                check.lane,
                check.change_id,
                check.commit_id,
                check.tree_id,
                check.parent_id,
                check.name,
                check.kind,
                check.status.as_str(),
                check.summary,
                check.output,
                check.tester,
                check.duration_ms as i64,
                check.created_at,
            ],
        )?;
        Ok(())
    }

    /// The latest result of each check for exactly this tree on this parent.
    pub fn checks_for(
        &self,
        tree_id: &str,
        parent_id: &str,
    ) -> Result<Vec<CheckResult>, MetaError> {
        let mut stmt = self.conn.prepare(
            "SELECT lane, change_id, commit_id, tree_id, parent_id, name, kind, status, summary,
                    output, tester, duration_ms, created_at
             FROM checks c
             WHERE tree_id = ?1 AND parent_id = ?2
               AND id = (SELECT MAX(id) FROM checks d
                         WHERE d.tree_id = c.tree_id AND d.parent_id = c.parent_id AND d.name = c.name)
             ORDER BY name",
        )?;
        let rows = stmt.query_map(params![tree_id, parent_id], check_from_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }
}

impl MetaStore {
    /// Set (replace) a lane's scope.
    pub fn set_lane_scope(&self, lane: &str, scope: &LaneScope, now: i64) -> Result<(), MetaError> {
        let globs =
            serde_json::to_string(&scope.globs).map_err(|e| MetaError::Corrupt(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO lane_scopes (lane, globs, exclusive, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(lane) DO UPDATE SET globs = ?2, exclusive = ?3, updated_at = ?4",
            params![lane, globs, scope.exclusive, now],
        )?;
        Ok(())
    }

    pub fn get_lane_scope(&self, lane: &str) -> Result<Option<LaneScope>, MetaError> {
        let row = self
            .conn
            .query_row(
                "SELECT globs, exclusive FROM lane_scopes WHERE lane = ?1",
                params![lane],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        row.map(|(globs, exclusive)| scope_from(&globs, exclusive))
            .transpose()
    }

    /// Every lane's scope, by lane name.
    pub fn list_lane_scopes(&self) -> Result<Vec<(String, LaneScope)>, MetaError> {
        let mut stmt = self
            .conn
            .prepare("SELECT lane, globs, exclusive FROM lane_scopes ORDER BY lane")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (lane, globs, exclusive) = row?;
            out.push((lane, scope_from(&globs, exclusive)?));
        }
        Ok(out)
    }

    /// Remove a lane's scope (releasing its lock, if exclusive).
    pub fn delete_lane_scope(&self, lane: &str) -> Result<(), MetaError> {
        self.conn
            .execute("DELETE FROM lane_scopes WHERE lane = ?1", params![lane])?;
        Ok(())
    }

    pub fn insert_approval(&self, approval: &Approval) -> Result<(), MetaError> {
        let files = serde_json::to_string(&approval.files)
            .map_err(|e| MetaError::Corrupt(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO approvals (lane, change_id, commit_id, tree_id, parent_id, actor_kind,
                                    actor_name, files, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                approval.lane,
                approval.change_id,
                approval.commit_id,
                approval.tree_id,
                approval.parent_id,
                approval.actor.kind.as_str(),
                approval.actor.name,
                files,
                approval.created_at,
            ],
        )?;
        Ok(())
    }

    /// The latest approval of exactly this tree on this parent.
    pub fn approval_for(
        &self,
        tree_id: &str,
        parent_id: &str,
    ) -> Result<Option<Approval>, MetaError> {
        let row = self
            .conn
            .query_row(
                "SELECT lane, change_id, commit_id, tree_id, parent_id, actor_kind, actor_name,
                        files, created_at
                 FROM approvals WHERE tree_id = ?1 AND parent_id = ?2
                 ORDER BY id DESC LIMIT 1",
                params![tree_id, parent_id],
                |row| {
                    Ok((
                        (
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                        ),
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                    ))
                },
            )
            .optional()?;
        let Some(((lane, change_id, commit_id, tree_id, parent_id), kind, name, files, at)) = row
        else {
            return Ok(None);
        };
        let kind: ActorKind = kind
            .parse()
            .map_err(|e| MetaError::Corrupt(format!("{e}")))?;
        let files: Vec<String> =
            serde_json::from_str(&files).map_err(|e| MetaError::Corrupt(e.to_string()))?;
        Ok(Some(Approval {
            lane,
            change_id,
            commit_id,
            tree_id,
            parent_id,
            actor: Actor {
                kind,
                name,
                model: None,
            },
            files,
            created_at: at,
        }))
    }
}

/// Handoff notes (schema v4).
impl MetaStore {
    pub fn set_note(&self, note: &HandoffNote) -> Result<(), MetaError> {
        self.conn.execute(
            "INSERT INTO notes (lane, text, actor, change_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(lane) DO UPDATE SET text = ?2, actor = ?3, change_id = ?4, updated_at = ?5",
            params![
                note.lane,
                note.text,
                note.actor,
                note.change_id,
                note.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn get_note(&self, lane: &str) -> Result<Option<HandoffNote>, MetaError> {
        Ok(self
            .conn
            .query_row(
                "SELECT lane, text, actor, change_id, updated_at FROM notes WHERE lane = ?1",
                params![lane],
                |row| {
                    Ok(HandoffNote {
                        lane: row.get(0)?,
                        text: row.get(1)?,
                        actor: row.get(2)?,
                        change_id: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Returns whether there was a note.
    pub fn clear_note(&self, lane: &str) -> Result<bool, MetaError> {
        Ok(self
            .conn
            .execute("DELETE FROM notes WHERE lane = ?1", params![lane])?
            > 0)
    }
}

/// The landing queue (schema v4).
impl MetaStore {
    /// Add a lane at the end of the queue. A lane already in it keeps its
    /// place and goes back to `queued` (so re-adding retries a failure).
    pub fn queue_add(&self, lane: &str, now: i64) -> Result<(), MetaError> {
        self.conn.execute(
            "INSERT INTO queue (lane, position, status, reason, added_at, updated_at)
             VALUES (?1, (SELECT COALESCE(MAX(position), 0) + 1 FROM queue), 'queued', NULL, ?2, ?2)
             ON CONFLICT(lane) DO UPDATE SET status = 'queued', reason = NULL, updated_at = ?2",
            params![lane, now],
        )?;
        Ok(())
    }

    pub fn queue_list(&self) -> Result<Vec<QueueEntry>, MetaError> {
        let mut stmt = self.conn.prepare(
            "SELECT lane, position, status, reason, added_at, updated_at
             FROM queue ORDER BY position",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (lane, position, status, reason, added_at, updated_at) = row?;
            let status = QueueStatus::parse(&status)
                .ok_or_else(|| MetaError::Corrupt(format!("unknown queue status {status:?}")))?;
            out.push(QueueEntry {
                lane,
                position,
                status,
                reason,
                added_at,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Returns whether the lane was queued.
    pub fn queue_remove(&self, lane: &str) -> Result<bool, MetaError> {
        Ok(self
            .conn
            .execute("DELETE FROM queue WHERE lane = ?1", params![lane])?
            > 0)
    }

    /// Record a failed attempt; returns whether the lane was queued.
    pub fn queue_fail(&self, lane: &str, reason: &str, now: i64) -> Result<bool, MetaError> {
        Ok(self.conn.execute(
            "UPDATE queue SET status = 'failed', reason = ?2, updated_at = ?3 WHERE lane = ?1",
            params![lane, reason, now],
        )? > 0)
    }
}

fn scope_from(globs: &str, exclusive: bool) -> Result<LaneScope, MetaError> {
    let globs: Vec<String> =
        serde_json::from_str(globs).map_err(|e| MetaError::Corrupt(e.to_string()))?;
    Ok(LaneScope { globs, exclusive })
}

const RUN_COLUMNS: &str = "id, lane, change_id, agent, model, kind, task, started_at, ended_at,
    duration_ms, exit_code, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
    cost_usd, num_turns";

impl MetaStore {
    /// Store a finished agent run (replacing an earlier record of the same run).
    pub fn upsert_run(&self, run: &AgentRunRecord) -> Result<(), MetaError> {
        let u = &run.usage;
        let int = |v: Option<u64>| v.map(|v| v as i64);
        self.conn.execute(
            &format!(
                "INSERT OR REPLACE INTO agent_runs ({RUN_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"
            ),
            params![
                run.id,
                run.lane,
                run.change_id,
                run.agent,
                run.model,
                run.kind,
                run.task,
                run.started_at,
                run.ended_at,
                int(run.duration_ms),
                run.exit_code,
                int(u.input_tokens),
                int(u.output_tokens),
                int(u.cache_read_tokens),
                int(u.cache_write_tokens),
                u.cost_usd,
                int(u.num_turns),
            ],
        )?;
        Ok(())
    }

    /// Runs that worked on a change, oldest first.
    pub fn runs_for_change(&self, change_id: &str) -> Result<Vec<AgentRunRecord>, MetaError> {
        self.query_runs("WHERE change_id = ?1", params![change_id])
    }

    /// Runs started at or after `since` (Unix seconds), optionally in one lane.
    pub fn runs_since(
        &self,
        since: i64,
        lane: Option<&str>,
    ) -> Result<Vec<AgentRunRecord>, MetaError> {
        match lane {
            Some(lane) => {
                self.query_runs("WHERE started_at >= ?1 AND lane = ?2", params![since, lane])
            }
            None => self.query_runs("WHERE started_at >= ?1", params![since]),
        }
    }

    fn query_runs(
        &self,
        filter: &str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<AgentRunRecord>, MetaError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM agent_runs {filter} ORDER BY started_at, id"
        ))?;
        let rows = stmt.query_map(args, |row| {
            let uint = |i: usize| -> rusqlite::Result<Option<u64>> {
                Ok(row.get::<_, Option<i64>>(i)?.map(|v| v.max(0) as u64))
            };
            Ok(AgentRunRecord {
                id: row.get(0)?,
                lane: row.get(1)?,
                change_id: row.get(2)?,
                agent: row.get(3)?,
                model: row.get(4)?,
                kind: row.get(5)?,
                task: row.get(6)?,
                started_at: row.get(7)?,
                ended_at: row.get(8)?,
                duration_ms: uint(9)?,
                exit_code: row.get(10)?,
                usage: RunUsage {
                    input_tokens: uint(11)?,
                    output_tokens: uint(12)?,
                    cache_read_tokens: uint(13)?,
                    cache_write_tokens: uint(14)?,
                    cost_usd: row.get(15)?,
                    num_turns: uint(16)?,
                },
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn check_from_row(row: &Row<'_>) -> rusqlite::Result<Result<CheckResult, MetaError>> {
    let status: String = row.get(7)?;
    let duration: i64 = row.get(11)?;
    let check = CheckResult {
        lane: row.get(0)?,
        change_id: row.get(1)?,
        commit_id: row.get(2)?,
        tree_id: row.get(3)?,
        parent_id: row.get(4)?,
        name: row.get(5)?,
        kind: row.get(6)?,
        status: crate::CheckStatus::Pass,
        summary: row.get(8)?,
        output: row.get(9)?,
        tester: row.get(10)?,
        duration_ms: duration.max(0) as u64,
        created_at: row.get(12)?,
    };
    Ok(status
        .parse()
        .map(|status| CheckResult { status, ..check })
        .map_err(|e: crate::ParseError| MetaError::Corrupt(e.0)))
}

fn provenance_from(
    kind: String,
    name: String,
    model: Option<String>,
    thread: Option<String>,
) -> Result<Provenance, MetaError> {
    let kind: ActorKind = kind
        .parse()
        .map_err(|e| MetaError::Corrupt(format!("{e}")))?;
    Ok(Provenance {
        actor: Actor { kind, name, model },
        thread,
    })
}

fn lane_from_row(row: &Row<'_>) -> rusqlite::Result<Result<Lane, MetaError>> {
    let status: String = row.get(8)?;
    let provenance = provenance_from(row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?);
    let name: String = row.get(0)?;
    let path: String = row.get(1)?;
    let change_id: String = row.get(2)?;
    let intent: String = row.get(3)?;
    let created_at: i64 = row.get(9)?;
    Ok((|| {
        Ok(Lane {
            name,
            path,
            change_id,
            intent,
            provenance: provenance?,
            status: status
                .parse()
                .map_err(|e| MetaError::Corrupt(format!("{e}")))?,
            created_at,
        })
    })())
}

fn landing_from_row(row: &Row<'_>) -> rusqlite::Result<Result<Landing, MetaError>> {
    let provenance = provenance_from(row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?);
    let change_id: String = row.get(0)?;
    let lane: String = row.get(1)?;
    let commit_id: String = row.get(2)?;
    let intent: String = row.get(3)?;
    let landed_at: i64 = row.get(8)?;
    Ok(provenance.map(|provenance| Landing {
        change_id,
        lane,
        commit_id,
        intent,
        provenance,
        landed_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_lane(name: &str) -> Lane {
        Lane {
            name: name.into(),
            path: format!("/tmp/lanes/{name}"),
            change_id: "zzzz".into(),
            intent: "add rate limiting".into(),
            provenance: Provenance {
                actor: Actor::agent("claude", Some("claude-opus-5-5".into())),
                thread: Some("t3://thread/123".into()),
            },
            status: LaneStatus::Open,
            created_at: 1,
        }
    }

    #[test]
    fn lanes_and_landings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = MetaStore::open(&dir.path().join("pons.db")).unwrap();
        let lane = sample_lane("rate-limit");
        store.insert_lane(&lane).unwrap();
        assert_eq!(store.get_lane("rate-limit").unwrap(), Some(lane.clone()));
        assert_eq!(store.list_lanes().unwrap(), vec![lane.clone()]);

        store
            .update_lane("rate-limit", "yyyy", "next thing", LaneStatus::Landed)
            .unwrap();
        let updated = store.get_lane("rate-limit").unwrap().unwrap();
        assert_eq!(updated.change_id, "yyyy");
        assert_eq!(updated.status, LaneStatus::Landed);

        let landing = Landing {
            change_id: "zzzz".into(),
            lane: "rate-limit".into(),
            commit_id: "abc".into(),
            intent: lane.intent.clone(),
            provenance: lane.provenance.clone(),
            landed_at: 2,
        };
        store.insert_landing(&landing).unwrap();
        let db = dir.path().join("pons.db");
        assert!(MetaStore::recorded_landing(&db, "abc", "zzzz", "rate-limit").unwrap());
        assert!(!MetaStore::recorded_landing(&db, "abc", "other", "rate-limit").unwrap());
        assert!(!MetaStore::recorded_landing(&db, "abc", "zzzz", "other").unwrap());
        assert!(!MetaStore::recorded_landing(&db, "other", "zzzz", "rate-limit").unwrap());
        let absent = dir.path().join("missing.db");
        assert!(MetaStore::recorded_landing(&absent, "abc", "zzzz", "rate-limit").is_err());
        assert!(!absent.exists());
        assert_eq!(
            store.landing_for_commit("abc").unwrap(),
            Some(landing.clone())
        );
        assert_eq!(store.recent_landings(10).unwrap(), vec![landing]);
    }

    #[test]
    fn latest_check_per_name_for_a_tree() {
        let dir = tempfile::tempdir().unwrap();
        let store = MetaStore::open(&dir.path().join("pons.db")).unwrap();
        let base = CheckResult {
            lane: "a".into(),
            change_id: "c".into(),
            commit_id: "k1".into(),
            tree_id: "t1".into(),
            parent_id: "p1".into(),
            name: "tests".into(),
            kind: "command".into(),
            status: crate::CheckStatus::Fail,
            summary: "exit 1".into(),
            output: String::new(),
            tester: "command".into(),
            duration_ms: 5,
            created_at: 1,
        };
        store.insert_check(&base).unwrap();
        store
            .insert_check(&CheckResult {
                status: crate::CheckStatus::Pass,
                created_at: 2,
                ..base.clone()
            })
            .unwrap();
        store
            .insert_check(&CheckResult {
                name: "lint".into(),
                ..base.clone()
            })
            .unwrap();
        store
            .insert_check(&CheckResult {
                tree_id: "t2".into(),
                ..base.clone()
            })
            .unwrap();
        let checks = store.checks_for("t1", "p1").unwrap();
        let summary: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.status)).collect();
        assert_eq!(
            summary,
            vec![
                ("lint", crate::CheckStatus::Fail),
                ("tests", crate::CheckStatus::Pass)
            ]
        );
        assert!(store.checks_for("t1", "other").unwrap().is_empty());
    }

    #[test]
    fn scopes_and_approvals_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = MetaStore::open(&dir.path().join("pons.db")).unwrap();
        let scope = LaneScope::new(&["src/auth/**".to_owned()], true).unwrap();
        store.set_lane_scope("a", &scope, 1).unwrap();
        assert_eq!(store.get_lane_scope("a").unwrap(), Some(scope.clone()));
        let shared = LaneScope {
            exclusive: false,
            ..scope.clone()
        };
        store.set_lane_scope("a", &shared, 2).unwrap();
        assert_eq!(
            store.list_lane_scopes().unwrap(),
            vec![("a".to_owned(), shared)]
        );
        store.delete_lane_scope("a").unwrap();
        assert_eq!(store.get_lane_scope("a").unwrap(), None);

        let approval = Approval {
            lane: "a".into(),
            change_id: "c".into(),
            commit_id: "k".into(),
            tree_id: "t".into(),
            parent_id: "p".into(),
            actor: Actor::human("aron"),
            files: vec!["pons.toml".into()],
            created_at: 3,
        };
        store.insert_approval(&approval).unwrap();
        assert_eq!(store.approval_for("t", "p").unwrap(), Some(approval));
        assert_eq!(store.approval_for("t", "other").unwrap(), None);
    }

    #[test]
    fn agent_runs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = MetaStore::open(&dir.path().join("pons.db")).unwrap();
        let run = AgentRunRecord {
            id: "r1".into(),
            lane: "a".into(),
            change_id: "c1".into(),
            agent: "claude".into(),
            kind: "task".into(),
            started_at: 10,
            usage: RunUsage {
                input_tokens: Some(5),
                cost_usd: Some(0.25),
                ..Default::default()
            },
            ..Default::default()
        };
        store.upsert_run(&run).unwrap();
        store.upsert_run(&run).unwrap();
        assert_eq!(store.runs_for_change("c1").unwrap(), vec![run.clone()]);
        assert_eq!(store.runs_since(11, None).unwrap(), vec![]);
        assert_eq!(store.runs_since(0, Some("a")).unwrap().len(), 1);
        assert_eq!(store.runs_since(0, Some("b")).unwrap().len(), 0);
    }

    #[test]
    fn reopening_keeps_data_and_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pons.db");
        MetaStore::open(&path)
            .unwrap()
            .insert_lane(&sample_lane("a"))
            .unwrap();
        let store = MetaStore::open(&path).unwrap();
        assert_eq!(store.list_lanes().unwrap().len(), 1);
    }

    #[test]
    fn notes_and_queue_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = MetaStore::open(&dir.path().join("pons.db")).unwrap();
        assert_eq!(store.get_note("a").unwrap(), None);
        let note = HandoffNote {
            lane: "a".into(),
            text: "done: x; next: y".into(),
            actor: "agent:claude".into(),
            change_id: "zz".into(),
            updated_at: 3,
        };
        store.set_note(&note).unwrap();
        store
            .set_note(&HandoffNote {
                text: "updated".into(),
                ..note.clone()
            })
            .unwrap();
        assert_eq!(store.get_note("a").unwrap().unwrap().text, "updated");
        assert!(store.clear_note("a").unwrap());
        assert!(!store.clear_note("a").unwrap());

        store.queue_add("b", 1).unwrap();
        store.queue_add("a", 2).unwrap();
        assert!(store.queue_fail("b", "checks failed", 3).unwrap());
        store.queue_add("b", 4).unwrap(); // retry keeps its place
        let queue = store.queue_list().unwrap();
        let lanes: Vec<_> = queue.iter().map(|e| e.lane.as_str()).collect();
        assert_eq!(lanes, ["b", "a"]);
        assert_eq!(queue[0].status, QueueStatus::Queued);
        assert_eq!(queue[0].reason, None);
        assert!(store.queue_remove("b").unwrap());
        assert_eq!(store.queue_list().unwrap().len(), 1);
    }
}

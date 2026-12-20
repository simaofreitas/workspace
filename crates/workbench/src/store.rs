//! The daemon's SQLite file. Records are kept as JSON beside the columns they are looked up by, so the schema can
//! grow without migrations while it settles. Events have the key (thread, seq) and are appended in one transaction
//! with the thread's seq, so a thread's events never have gaps.

use crate::schema::{Artifact, Event, NewEvent, PipelineWrite, Session, Thread};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::sync::Mutex;

pub struct Store {
    db: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(db)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS threads (
                 id TEXT PRIMARY KEY,
                 seq INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL,
                 record TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY,
                 thread TEXT NOT NULL REFERENCES threads(id),
                 record TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS sessions_by_thread ON sessions(thread);
             CREATE TABLE IF NOT EXISTS artifacts (
                 id TEXT PRIMARY KEY,
                 thread TEXT NOT NULL REFERENCES threads(id),
                 produced_by TEXT NOT NULL,
                 record TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS artifacts_by_thread ON artifacts(thread);
             CREATE TABLE IF NOT EXISTS events (
                 thread TEXT NOT NULL REFERENCES threads(id),
                 seq INTEGER NOT NULL,
                 record TEXT NOT NULL,
                 PRIMARY KEY (thread, seq)
             );
             CREATE TABLE IF NOT EXISTS pipeline_writes (
                 id TEXT PRIMARY KEY,
                 item TEXT NOT NULL,
                 record TEXT NOT NULL
             );",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    pub fn put_thread(&self, thread: &Thread) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO threads (id, seq, updated_at, record) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at, record = excluded.record",
            params![thread.id, thread.seq, thread.updated_at.to_rfc3339(), serde_json::to_string(thread)?],
        )?;
        Ok(())
    }

    pub fn get_thread(&self, id: &str) -> Result<Option<Thread>> {
        let db = self.db.lock().unwrap();
        let row: Option<(String, u64)> = db
            .query_row("SELECT record, seq FROM threads WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        row.map(|(json, seq)| {
            let mut thread: Thread = serde_json::from_str(&json)?;
            thread.seq = seq;
            Ok(thread)
        })
        .transpose()
    }

    /// Threads, most recently changed first.
    pub fn list_threads(&self, limit: usize) -> Result<Vec<Thread>> {
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT record, seq FROM threads ORDER BY updated_at DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
        })?;
        rows.map(|row| {
            let (json, seq) = row?;
            let mut thread: Thread = serde_json::from_str(&json)?;
            thread.seq = seq;
            Ok(thread)
        })
        .collect()
    }

    /// Change a thread's record in place; `seq` is kept as the events set it.
    pub fn update_thread(&self, id: &str, change: impl FnOnce(&mut Thread)) -> Result<Thread> {
        let mut thread = self
            .get_thread(id)?
            .with_context(|| format!("no thread {id}"))?;
        change(&mut thread);
        thread.updated_at = Utc::now();
        self.put_thread(&thread)?;
        Ok(thread)
    }

    pub fn put_session(&self, session: &Session) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO sessions (id, thread, record) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET record = excluded.record",
            params![session.id, session.thread, serde_json::to_string(session)?],
        )?;
        Ok(())
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let db = self.db.lock().unwrap();
        let json: Option<String> = db
            .query_row("SELECT record FROM sessions WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        json.map(|j| Ok(serde_json::from_str(&j)?)).transpose()
    }

    pub fn update_session(&self, id: &str, change: impl FnOnce(&mut Session)) -> Result<Session> {
        let mut session = self
            .get_session(id)?
            .with_context(|| format!("no session {id}"))?;
        change(&mut session);
        self.put_session(&session)?;
        Ok(session)
    }

    pub fn sessions_of(&self, thread: &str) -> Result<Vec<Session>> {
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT record FROM sessions WHERE thread = ?1 ORDER BY rowid")?;
        let rows = stmt.query_map([thread], |r| r.get::<_, String>(0))?;
        rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
    }

    pub fn put_artifact(&self, artifact: &Artifact) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO artifacts (id, thread, produced_by, record) VALUES (?1, ?2, ?3, ?4)",
            params![
                artifact.id,
                artifact.thread,
                artifact.produced_by,
                serde_json::to_string(artifact)?
            ],
        )?;
        Ok(())
    }

    /// A thread's artifacts, oldest first.
    pub fn artifacts_of(&self, thread: &str) -> Result<Vec<Artifact>> {
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT record FROM artifacts WHERE thread = ?1 ORDER BY rowid")?;
        let rows = stmt.query_map([thread], |r| r.get::<_, String>(0))?;
        rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
    }

    pub fn put_pipeline_write(&self, write: &PipelineWrite) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO pipeline_writes (id, item, record) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET record = excluded.record",
            params![write.id, write.item, serde_json::to_string(write)?],
        )?;
        Ok(())
    }

    pub fn get_pipeline_write(&self, id: &str) -> Result<Option<PipelineWrite>> {
        let db = self.db.lock().unwrap();
        let json: Option<String> = db
            .query_row(
                "SELECT record FROM pipeline_writes WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|j| Ok(serde_json::from_str(&j)?)).transpose()
    }

    /// Claim a write that waits on the person, so two presses of Approve can't both send it: under one lock, a pending
    /// write becomes `sent` and comes back with `true`; any other comes back unchanged with `false`.
    pub fn claim_pipeline_write(
        &self,
        id: &str,
        by: &str,
    ) -> Result<Option<(PipelineWrite, bool)>> {
        let db = self.db.lock().unwrap();
        let json: Option<String> = db
            .query_row(
                "SELECT record FROM pipeline_writes WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(None) };
        let mut write: PipelineWrite = serde_json::from_str(&json)?;
        let claimed = write.state == crate::schema::WriteState::Pending;
        if claimed {
            write.state = crate::schema::WriteState::Sent;
            write.by = by.into();
            db.execute(
                "UPDATE pipeline_writes SET record = ?2 WHERE id = ?1",
                params![write.id, serde_json::to_string(&write)?],
            )?;
        }
        Ok(Some((write, claimed)))
    }

    /// What the workbench wrote to the pipeline, newest first.
    pub fn pipeline_writes(&self, limit: usize) -> Result<Vec<PipelineWrite>> {
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT record FROM pipeline_writes ORDER BY rowid DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| r.get::<_, String>(0))?;
        rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
    }

    /// Append an event to a thread, giving it the next seq. The thread's seq moves in the same transaction.
    pub fn append(&self, thread: &str, event: NewEvent) -> Result<Event> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let seq: Option<u64> = tx
            .query_row("SELECT seq FROM threads WHERE id = ?1", [thread], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(seq) = seq else {
            bail!("no thread {thread}")
        };
        let event = Event {
            thread: thread.into(),
            seq: seq + 1,
            at: Utc::now(),
            kind: event.kind,
            actor: event.actor,
            session: event.session,
            summary: event.summary,
            data: event.data,
        };
        tx.execute(
            "INSERT INTO events (thread, seq, record) VALUES (?1, ?2, ?3)",
            params![thread, event.seq, serde_json::to_string(&event)?],
        )?;
        tx.execute(
            "UPDATE threads SET seq = ?2, updated_at = ?3 WHERE id = ?1",
            params![thread, event.seq, event.at.to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(event)
    }

    /// A thread's events after `after`, in order.
    pub fn events_after(&self, thread: &str, after: u64, limit: usize) -> Result<Vec<Event>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT record FROM events WHERE thread = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![thread, after, limit as i64], |r| {
            r.get::<_, String>(0)
        })?;
        rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Actor, EventType, Origin, SCHEMA_VERSION, ThreadStatus, new_id};

    fn thread() -> Thread {
        Thread {
            schema_version: SCHEMA_VERSION,
            id: new_id("thr"),
            kind: "task".into(),
            title: "Try it".into(),
            owner: "simao@solea.ai".into(),
            origin: Origin::manual(),
            status: ThreadStatus::Queued,
            repo: None,
            branch: None,
            base_sha: None,
            base_ref: None,
            stages: vec![],
            sessions: vec![],
            watches: vec![],
            seq: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn events_get_gapless_seqs_per_thread() {
        let store = Store::in_memory().unwrap();
        let (a, b) = (thread(), thread());
        store.put_thread(&a).unwrap();
        store.put_thread(&b).unwrap();
        for _ in 0..3 {
            store
                .append(
                    &a.id,
                    NewEvent::new(EventType::SessionMessage, Actor::system()),
                )
                .unwrap();
        }
        let first_b = store
            .append(
                &b.id,
                NewEvent::new(EventType::ThreadCreated, Actor::system()),
            )
            .unwrap();
        assert_eq!(first_b.seq, 1);
        let events = store.events_after(&a.id, 1, 100).unwrap();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(store.get_thread(&a.id).unwrap().unwrap().seq, 3);
    }

    #[test]
    fn rewriting_a_thread_keeps_its_seq() {
        let store = Store::in_memory().unwrap();
        let t = thread();
        store.put_thread(&t).unwrap();
        store
            .append(
                &t.id,
                NewEvent::new(EventType::ThreadCreated, Actor::system()),
            )
            .unwrap();
        store
            .update_thread(&t.id, |t| t.status = ThreadStatus::Running)
            .unwrap();
        let back = store.get_thread(&t.id).unwrap().unwrap();
        assert_eq!((back.seq, back.status), (1, ThreadStatus::Running));
    }

    #[test]
    fn appending_to_an_unknown_thread_fails() {
        let store = Store::in_memory().unwrap();
        assert!(
            store
                .append(
                    "thr_nothere000000",
                    NewEvent::new(EventType::ThreadCreated, Actor::system())
                )
                .is_err()
        );
    }
}

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::transport::{FlowClass, TransportKind};

const KEEP_ROWS: i64 = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Mixnet,
    Clearnet,
    Simulated,
    Blocked,
}

impl From<TransportKind> for Route {
    fn from(kind: TransportKind) -> Self {
        match kind {
            TransportKind::Nym => Self::Mixnet,
            TransportKind::Simulated => Self::Simulated,
            TransportKind::Clearnet => Self::Clearnet,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NewFlow {
    pub flow: FlowClass,
    pub host: String,
    pub rpc_method: Option<String>,
    pub route: Route,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub reason: Option<String>,
    /// Same value for every attempt made for one caller request.
    pub request: u32,
    /// Starts at 1.
    pub attempt: u32,
    /// Tunnel session that carried the attempt.
    pub session: u64,
}

/// One row, in the shape served by /api/flows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowRecord {
    pub id: i64,
    pub ts: String,
    pub flow: FlowClass,
    pub host: String,
    pub rpc_method: Option<String>,
    pub route: Route,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub reason: Option<String>,
    /// Same value for every attempt made for one caller request.
    pub request: u32,
    /// Starts at 1.
    pub attempt: u32,
    /// Tunnel session that carried the attempt.
    pub session: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostRate {
    pub host: String,
    pub route: Route,
    pub requests: u32,
    pub first_attempt_ok: u32,
    pub after_retry_ok: u32,
}

/// Local log of outbound flows. It has no column for params, addresses or payloads.
pub struct AuditLog {
    db: Mutex<Connection>,
    events: broadcast::Sender<FlowRecord>,
}

impl AuditLog {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let db = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Self::init(db)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS flows (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts TEXT NOT NULL,
                flow TEXT NOT NULL,
                host TEXT NOT NULL,
                rpc_method TEXT,
                route TEXT NOT NULL,
                status INTEGER,
                latency_ms INTEGER NOT NULL,
                reason TEXT,
                request INTEGER NOT NULL DEFAULT 0,
                attempt INTEGER NOT NULL DEFAULT 1,
                session INTEGER NOT NULL DEFAULT 0
            );",
        )?;
        let sql = "SELECT COUNT(*) FROM pragma_table_info('flows') WHERE name = 'attempt'";
        if db.query_row(sql, [], |r| r.get::<_, i64>(0))? == 0 {
            db.execute_batch(
                "ALTER TABLE flows ADD COLUMN request INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE flows ADD COLUMN attempt INTEGER NOT NULL DEFAULT 1;
                 ALTER TABLE flows ADD COLUMN session INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        Ok(Self {
            db: Mutex::new(db),
            events: broadcast::channel(256).0,
        })
    }

    pub fn record(&self, flow: NewFlow) -> Result<FlowRecord> {
        let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        db.execute(
            "INSERT INTO flows (ts, flow, host, rpc_method, route, status, latency_ms, reason,
                request, attempt, session)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                ts,
                tag(&flow.flow)?,
                flow.host,
                flow.rpc_method,
                tag(&flow.route)?,
                flow.status,
                flow.latency_ms as i64,
                flow.reason,
                flow.request,
                flow.attempt,
                flow.session as i64
            ],
        )?;
        let id = db.last_insert_rowid();
        if id % 1000 == 0 {
            db.execute("DELETE FROM flows WHERE id <= ?1", [id - KEEP_ROWS])?;
        }
        drop(db);
        let record = FlowRecord {
            id,
            ts,
            flow: flow.flow,
            host: flow.host,
            rpc_method: flow.rpc_method,
            route: flow.route,
            status: flow.status,
            latency_ms: flow.latency_ms,
            reason: flow.reason,
            request: flow.request,
            attempt: flow.attempt,
            session: flow.session,
        };
        let _ = self.events.send(record.clone());
        Ok(record)
    }

    /// Newest first.
    pub fn recent(&self, limit: usize) -> Result<Vec<FlowRecord>> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = db.prepare(
            "SELECT id, ts, flow, host, rpc_method, route, status, latency_ms, reason,
                request, attempt, session
             FROM flows ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((
                r.get::<_, String>(2)?,
                r.get::<_, String>(5)?,
                FlowRecord {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    flow: FlowClass::RpcRead,
                    host: r.get(3)?,
                    rpc_method: r.get(4)?,
                    route: Route::Blocked,
                    status: r.get(6)?,
                    latency_ms: r.get::<_, i64>(7)? as u64,
                    reason: r.get(8)?,
                    request: r.get(9)?,
                    attempt: r.get(10)?,
                    session: r.get::<_, i64>(11)? as u64,
                },
            ))
        })?;
        rows.map(|row| {
            let (flow, route, mut rec) = row?;
            rec.flow = serde_json::from_value(flow.into())?;
            rec.route = serde_json::from_value(route.into())?;
            Ok(rec)
        })
        .collect()
    }

    /// Success is a 2xx status. A request counts for the host it was sent to first, and
    /// counts as recovered if any later attempt, on any host, got a 2xx.
    pub fn success_by_host(&self) -> Result<Vec<HostRate>> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = db.prepare(
            "SELECT first.host, first.route, COUNT(*), SUM(first.ok), SUM(whole.ok) FROM
                (SELECT request, host, route, MAX(COALESCE(status, 0) BETWEEN 200 AND 299) ok
                 FROM flows WHERE attempt = 1 AND flow <> 'tunnel' GROUP BY request) first
             JOIN
                (SELECT request, MAX(COALESCE(status, 0) BETWEEN 200 AND 299) ok
                 FROM flows WHERE flow <> 'tunnel' GROUP BY request) whole
             USING (request) GROUP BY first.host, first.route ORDER BY first.host",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                HostRate {
                    host: r.get(0)?,
                    route: Route::Blocked,
                    requests: r.get(2)?,
                    first_attempt_ok: r.get(3)?,
                    after_retry_ok: r.get(4)?,
                },
            ))
        })?;
        rows.map(|row| {
            let (route, mut rate) = row?;
            rate.route = serde_json::from_value(route.into())?;
            Ok(rate)
        })
        .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<FlowRecord> {
        self.events.subscribe()
    }
}

fn tag<T: Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => anyhow::bail!("not a string tag: {other}"),
    }
}

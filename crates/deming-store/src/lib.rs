//! History of runs, measurements and experiments in one SQLite database per workspace.
//!
//! Rows go through a bounded queue to one writer thread, which writes them in batches. A full queue makes the sender
//! wait: nothing is dropped. A failed write is reported by [`Store::flush`], and with it by the end of every run.

mod recorder;
mod sampler;
pub mod schema;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deming_core::{DemingError, Result};
use rusqlite::{Connection, TransactionBehavior};
use tokio::sync::{mpsc, oneshot};

pub use recorder::{Recorder, RunLabel};
pub use rusqlite;
pub use sampler::Watched;

/// File name in the workspace.
pub const FILE_NAME: &str = "deming.db";
const QUEUE: usize = 10_000;
const BATCH: usize = 2_000;
/// How long rows gather before they are written.
const GATHER: Duration = Duration::from_millis(100);

type Row = Box<dyn FnOnce(&Connection) -> rusqlite::Result<()> + Send>;

enum Message {
    Row(Row),
    Flush(oneshot::Sender<Option<String>>),
}

fn db_error(e: impl std::fmt::Display) -> DemingError {
    DemingError::Other(format!("database: {e}"))
}

/// An open database.
#[derive(Clone)]
pub struct Store {
    path: Arc<PathBuf>,
    tx: mpsc::Sender<Message>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Store").field(&self.path).finish()
    }
}

/// SQLite does not wait for others while it changes the journal mode of a new database, so this does.
fn use_wal(c: &Connection) -> Result<()> {
    let mode = || c.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0));
    let start = std::time::Instant::now();
    loop {
        if mode().is_ok_and(|m| m == "wal") {
            return Ok(());
        }
        match c.pragma_update(None, "journal_mode", "WAL") {
            Ok(()) => return Ok(()),
            Err(e) if start.elapsed() > Duration::from_secs(30) => return Err(db_error(e)),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn connect(path: &Path) -> Result<Connection> {
    let mut c = Connection::open(path).map_err(db_error)?;
    c.busy_timeout(Duration::from_secs(30)).map_err(db_error)?;
    use_wal(&c)?;
    c.pragma_update(None, "synchronous", "NORMAL").map_err(db_error)?;
    c.pragma_update(None, "foreign_keys", true).map_err(db_error)?;
    schema::migrate(&mut c).map_err(db_error)?;
    Ok(c)
}

impl Store {
    /// Opens or creates the database of a workspace.
    pub fn open(workspace: &Path) -> Result<Self> {
        std::fs::create_dir_all(workspace)?;
        let path = workspace.join(FILE_NAME);
        let conn = connect(&path)?;
        let (tx, rx) = mpsc::channel(QUEUE);
        std::thread::Builder::new().name("deming-db".to_string()).spawn(move || write_loop(conn, rx))?;
        Ok(Self { path: Arc::new(path), tx })
    }

    /// A connection of the caller's own, for reading and for changes that must not wait in the queue.
    pub fn connection(&self) -> Result<Connection> {
        connect(&self.path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queues rows; waits while the queue is full.
    pub(crate) async fn push(&self, row: impl FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static) {
        let _ = self.tx.send(Message::Row(Box::new(row))).await;
    }

    pub(crate) fn push_blocking(&self, row: impl FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static) {
        let _ = self.tx.blocking_send(Message::Row(Box::new(row)));
    }

    /// Waits until everything queued so far is on disk, and fails if anything ever could not be written.
    pub async fn flush(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        let gone = || db_error("the writer has stopped");
        self.tx.send(Message::Flush(tx)).await.map_err(|_| gone())?;
        match rx.await.map_err(|_| gone())? {
            None => Ok(()),
            Some(e) => Err(db_error(format!("rows were lost: {e}"))),
        }
    }
}

fn write_loop(mut conn: Connection, mut rx: mpsc::Receiver<Message>) {
    let error: Mutex<Option<String>> = Mutex::new(None);
    let fail = |e: rusqlite::Error| {
        if let Ok(mut g) = error.lock() {
            g.get_or_insert(e.to_string());
        }
    };
    let mut batch = Vec::with_capacity(BATCH);
    while rx.blocking_recv_many(&mut batch, BATCH) > 0 {
        if batch.len() < BATCH && !batch.iter().any(|m| matches!(m, Message::Flush(_))) {
            std::thread::sleep(GATHER);
            while batch.len() < BATCH {
                let Ok(m) = rx.try_recv() else { break };
                batch.push(m);
            }
        }
        let mut waiting = Vec::new();
        match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            Ok(tx) => {
                for m in batch.drain(..) {
                    match m {
                        // one bad row must not take the others with it
                        Message::Row(row) => row(&tx).unwrap_or_else(&fail),
                        Message::Flush(done) => waiting.push(done),
                    }
                }
                tx.commit().unwrap_or_else(&fail);
            }
            Err(e) => {
                fail(e);
                waiting.extend(batch.drain(..).filter_map(|m| match m {
                    Message::Flush(done) => Some(done),
                    Message::Row(_) => None,
                }));
            }
        }
        let state = error.lock().ok().and_then(|g| g.clone());
        for w in waiting {
            let _ = w.send(state.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("deming-store-{}", uuid::Uuid::new_v4()))
    }

    #[tokio::test]
    async fn rows_survive_reopening_and_errors_are_reported() {
        let d = dir();
        let s = Store::open(&d).unwrap();
        for i in 0..5000 {
            s.push(move |c| {
                c.execute("INSERT INTO machine_samples VALUES (?1, 1, 2.0, 3, 4)", [i]).map(|_| ())
            })
            .await;
        }
        s.flush().await.unwrap();
        let again = Store::open(&d).unwrap();
        let n: i64 = again.connection().unwrap().query_row("SELECT count(*) FROM machine_samples", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 5000);
        s.push(|c| c.execute("INSERT INTO nowhere VALUES (1)", []).map(|_| ())).await;
        assert!(s.flush().await.unwrap_err().to_string().contains("nowhere"));
        drop((s, again));
        std::thread::sleep(Duration::from_millis(200));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_newer_database_is_refused_and_many_may_migrate_at_once() {
        let d = dir();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| Store::open(&d).unwrap());
            }
        });
        let c = connect(&d.join(FILE_NAME)).unwrap();
        c.pragma_update(None, "user_version", schema::VERSION + 1).unwrap();
        assert!(Store::open(&d).unwrap_err().to_string().contains("update Deming"));
        drop(c);
        let _ = std::fs::remove_dir_all(d);
    }
}

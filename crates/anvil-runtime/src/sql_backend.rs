//! Dual-backend synchronous SQL abstraction (`SQLite` + `PostgreSQL`) for `DaemonStore`.
//!
//! Keeps ONE canonical implementation of all 28 `DaemonStore` tables and ~120 queries in
//! `event_log.rs` while allowing prod daemons to run on pooled PostgreSQL (`--database-url` /
//! `ANVIL_DATABASE_URL`) and tests/local dev to run zero-config on bundled SQLite.
//!
//! For PostgreSQL, queries and multi-statement transactions execute on a dedicated background
//! Tokio runtime (`PgSyncPool`), so callers can safely invoke `DaemonStore` methods from sync
//! threads, `#[tokio::test]` (`current_thread`), or `multi_thread` Tokio workers without ever
//! hitting nested-runtime panics.

use std::error::Error as StdError;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use rusqlite::types::ToSqlOutput;
use tokio::sync::mpsc as tokio_mpsc;
use tokio_postgres::types::private::BytesMut;
use tokio_postgres::types::{IsNull, ToSql as PgToSql, Type as PgType};
use tokio_postgres::{Config as PgConfig, NoTls, Row as PgRow};

/// Advisory lock ID acquired for `DbTxBehavior::Immediate` transactions on PostgreSQL,
/// providing the same write-serialization guarantee as SQLite's `BEGIN IMMEDIATE` for
/// monotonic `daemon_events.seq` appends and atomic Goal Director dispatch claims.
const PG_IMMEDIATE_ADVISORY_LOCK_KEY: i64 = 7_184_221;

#[derive(Debug)]
pub enum DbError {
    QueryReturnedNoRows,
    Message(String),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueryReturnedNoRows => write!(f, "query returned no rows"),
            Self::Message(msg) => write!(f, "{msg}"),
        }
    }
}

impl StdError for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(err: rusqlite::Error) -> Self {
        match err {
            rusqlite::Error::QueryReturnedNoRows => Self::QueryReturnedNoRows,
            other => Self::Message(other.to_string()),
        }
    }
}

impl From<tokio_postgres::Error> for DbError {
    fn from(err: tokio_postgres::Error) -> Self {
        Self::Message(err.to_string())
    }
}

impl From<deadpool_postgres::PoolError> for DbError {
    fn from(err: deadpool_postgres::PoolError) -> Self {
        Self::Message(err.to_string())
    }
}

pub type DbResult<T> = std::result::Result<T, DbError>;

/// Drop-in equivalent of `rusqlite::OptionalExtension` for [`DbResult`].
pub trait DbOptionalExtension<T> {
    fn optional(self) -> DbResult<Option<T>>;
}

impl<T> DbOptionalExtension<T> for DbResult<T> {
    fn optional(self) -> DbResult<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(DbError::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Backend-agnostic SQL bind parameter.
#[derive(Debug, Clone)]
pub enum DbValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
}

impl From<String> for DbValue {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}

impl From<&String> for DbValue {
    fn from(v: &String) -> Self {
        Self::Text(v.clone())
    }
}

impl From<&str> for DbValue {
    fn from(v: &str) -> Self {
        Self::Text(v.to_string())
    }
}

impl From<&&str> for DbValue {
    fn from(v: &&str) -> Self {
        Self::Text((*v).to_string())
    }
}

impl From<i64> for DbValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<&i64> for DbValue {
    fn from(v: &i64) -> Self {
        Self::Int(*v)
    }
}

impl From<i32> for DbValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<&i32> for DbValue {
    fn from(v: &i32) -> Self {
        Self::Int(i64::from(*v))
    }
}

impl From<u32> for DbValue {
    fn from(v: u32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<usize> for DbValue {
    fn from(v: usize) -> Self {
        Self::Int(v as i64)
    }
}

impl From<f64> for DbValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<&f64> for DbValue {
    fn from(v: &f64) -> Self {
        Self::Float(*v)
    }
}

impl From<bool> for DbValue {
    fn from(v: bool) -> Self {
        Self::Int(if v { 1 } else { 0 })
    }
}

impl<T> From<Option<T>> for DbValue
where
    T: Into<DbValue>,
{
    fn from(opt: Option<T>) -> Self {
        match opt {
            Some(v) => v.into(),
            None => Self::Null,
        }
    }
}

impl From<&Option<String>> for DbValue {
    fn from(opt: &Option<String>) -> Self {
        match opt {
            Some(s) => Self::Text(s.clone()),
            None => Self::Null,
        }
    }
}

impl From<&Option<&str>> for DbValue {
    fn from(opt: &Option<&str>) -> Self {
        match opt {
            Some(s) => Self::Text((*s).to_string()),
            None => Self::Null,
        }
    }
}

impl From<&Option<i64>> for DbValue {
    fn from(opt: &Option<i64>) -> Self {
        match opt {
            Some(v) => Self::Int(*v),
            None => Self::Null,
        }
    }
}

impl From<&Option<f64>> for DbValue {
    fn from(opt: &Option<f64>) -> Self {
        match opt {
            Some(v) => Self::Float(*v),
            None => Self::Null,
        }
    }
}

impl From<&DbValue> for DbValue {
    fn from(v: &DbValue) -> Self {
        v.clone()
    }
}

impl rusqlite::ToSql for DbValue {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        match self {
            DbValue::Null => Ok(ToSqlOutput::Owned(rusqlite::types::Value::Null)),
            DbValue::Int(v) => Ok(ToSqlOutput::Owned(rusqlite::types::Value::Integer(*v))),
            DbValue::Float(v) => Ok(ToSqlOutput::Owned(rusqlite::types::Value::Real(*v))),
            DbValue::Text(s) => Ok(ToSqlOutput::Borrowed(rusqlite::types::ValueRef::Text(
                s.as_bytes(),
            ))),
        }
    }
}

impl PgToSql for DbValue {
    fn to_sql(
        &self,
        ty: &PgType,
        out: &mut BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn StdError + Sync + Send>> {
        match self {
            DbValue::Null => Ok(IsNull::Yes),
            DbValue::Int(v) => match *ty {
                PgType::INT4 => {
                    let narrowed = i32::try_from(*v)
                        .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?;
                    narrowed.to_sql(ty, out)
                }
                PgType::INT2 => {
                    let narrowed = i16::try_from(*v)
                        .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?;
                    narrowed.to_sql(ty, out)
                }
                PgType::FLOAT8 => (*v as f64).to_sql(ty, out),
                PgType::FLOAT4 => (*v as f32).to_sql(ty, out),
                PgType::BOOL => (*v != 0).to_sql(ty, out),
                PgType::TEXT | PgType::VARCHAR => v.to_string().to_sql(ty, out),
                _ => v.to_sql(ty, out),
            },
            DbValue::Float(v) => match *ty {
                PgType::FLOAT4 => (*v as f32).to_sql(ty, out),
                PgType::TEXT | PgType::VARCHAR => v.to_string().to_sql(ty, out),
                _ => v.to_sql(ty, out),
            },
            DbValue::Text(s) => {
                if s.as_bytes().contains(&0) {
                    s.replace('\0', "").to_sql(ty, out)
                } else {
                    s.to_sql(ty, out)
                }
            }
        }
    }

    fn accepts(ty: &PgType) -> bool {
        matches!(
            *ty,
            PgType::TEXT
                | PgType::VARCHAR
                | PgType::BPCHAR
                | PgType::UNKNOWN
                | PgType::INT8
                | PgType::INT4
                | PgType::INT2
                | PgType::FLOAT8
                | PgType::FLOAT4
                | PgType::BOOL
                | PgType::JSON
                | PgType::JSONB
        )
    }

    tokio_postgres::types::to_sql_checked!();
}

/// Convert `[]`, `db_params![...]`, `Vec<DbValue>`, or `params_from_iter(...)` into `Vec<DbValue>`.
pub trait IntoDbParams {
    fn into_db_params(self) -> Vec<DbValue>;
}

impl IntoDbParams for Vec<DbValue> {
    fn into_db_params(self) -> Vec<DbValue> {
        self
    }
}

impl IntoDbParams for &[DbValue] {
    fn into_db_params(self) -> Vec<DbValue> {
        self.to_vec()
    }
}

impl<const N: usize> IntoDbParams for [DbValue; N] {
    fn into_db_params(self) -> Vec<DbValue> {
        self.into_iter().collect()
    }
}

/// Borrow-preserving conversion into [`DbValue`] (matching `rusqlite::params!` auto-borrowing).
pub trait ToDbValue {
    fn to_db_value(&self) -> DbValue;
}

impl<T: ToDbValue + ?Sized> ToDbValue for &T {
    fn to_db_value(&self) -> DbValue {
        (**self).to_db_value()
    }
}

impl ToDbValue for DbValue {
    fn to_db_value(&self) -> DbValue {
        self.clone()
    }
}

impl ToDbValue for String {
    fn to_db_value(&self) -> DbValue {
        DbValue::Text(self.clone())
    }
}

impl ToDbValue for str {
    fn to_db_value(&self) -> DbValue {
        DbValue::Text(self.to_string())
    }
}

impl ToDbValue for i64 {
    fn to_db_value(&self) -> DbValue {
        DbValue::Int(*self)
    }
}

impl ToDbValue for i32 {
    fn to_db_value(&self) -> DbValue {
        DbValue::Int(i64::from(*self))
    }
}

impl ToDbValue for u32 {
    fn to_db_value(&self) -> DbValue {
        DbValue::Int(i64::from(*self))
    }
}

impl ToDbValue for usize {
    fn to_db_value(&self) -> DbValue {
        DbValue::Int(*self as i64)
    }
}

impl ToDbValue for f64 {
    fn to_db_value(&self) -> DbValue {
        DbValue::Float(*self)
    }
}

impl ToDbValue for bool {
    fn to_db_value(&self) -> DbValue {
        DbValue::Int(if *self { 1 } else { 0 })
    }
}

impl<T: ToDbValue> ToDbValue for Option<T> {
    fn to_db_value(&self) -> DbValue {
        match self {
            Some(v) => v.to_db_value(),
            None => DbValue::Null,
        }
    }
}

pub fn params_from_iter<I, T>(iter: I) -> Vec<DbValue>
where
    I: IntoIterator<Item = T>,
    T: ToDbValue,
{
    iter.into_iter().map(|v| v.to_db_value()).collect()
}

macro_rules! db_params {
    () => {
        Vec::<$crate::sql_backend::DbValue>::new()
    };
    ($($x:expr),+ $(,)?) => {
        vec![$($crate::sql_backend::ToDbValue::to_db_value(&($x))),+]
    };
}
pub(crate) use db_params;

/// Backend-agnostic row reader matching `rusqlite::Row::get::<_, T>(idx)`.
pub enum DbRow<'a> {
    Sqlite(&'a rusqlite::Row<'a>),
    Postgres(&'a PgRow),
}

pub trait DbRowIndex {
    fn as_usize(self) -> usize;
}

impl DbRowIndex for usize {
    fn as_usize(self) -> usize {
        self
    }
}

pub trait FromDbValue: Sized {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self>;
    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self>;
}

impl FromDbValue for String {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        row.try_get::<_, String>(idx).map_err(DbError::from)
    }
}

impl FromDbValue for Option<String> {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        row.try_get::<_, Option<String>>(idx).map_err(DbError::from)
    }
}

impl FromDbValue for i64 {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        let col_type = row.columns().get(idx).map(|c| c.type_());
        match col_type {
            Some(&PgType::INT4) => row
                .try_get::<_, i32>(idx)
                .map(i64::from)
                .map_err(DbError::from),
            Some(&PgType::INT2) => row
                .try_get::<_, i16>(idx)
                .map(i64::from)
                .map_err(DbError::from),
            Some(&PgType::BOOL) => row
                .try_get::<_, bool>(idx)
                .map(|b| if b { 1 } else { 0 })
                .map_err(DbError::from),
            _ => row.try_get::<_, i64>(idx).map_err(DbError::from),
        }
    }
}

impl FromDbValue for Option<i64> {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        let col_type = row.columns().get(idx).map(|c| c.type_());
        match col_type {
            Some(&PgType::INT4) => row
                .try_get::<_, Option<i32>>(idx)
                .map(|v| v.map(i64::from))
                .map_err(DbError::from),
            Some(&PgType::INT2) => row
                .try_get::<_, Option<i16>>(idx)
                .map(|v| v.map(i64::from))
                .map_err(DbError::from),
            Some(&PgType::BOOL) => row
                .try_get::<_, Option<bool>>(idx)
                .map(|v| v.map(|b| if b { 1 } else { 0 }))
                .map_err(DbError::from),
            _ => row.try_get::<_, Option<i64>>(idx).map_err(DbError::from),
        }
    }
}

impl FromDbValue for f64 {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        let col_type = row.columns().get(idx).map(|c| c.type_());
        match col_type {
            Some(&PgType::FLOAT4) => row
                .try_get::<_, f32>(idx)
                .map(f64::from)
                .map_err(DbError::from),
            Some(&PgType::INT8) => row
                .try_get::<_, i64>(idx)
                .map(|v| v as f64)
                .map_err(DbError::from),
            Some(&PgType::INT4) => row
                .try_get::<_, i32>(idx)
                .map(f64::from)
                .map_err(DbError::from),
            _ => row.try_get::<_, f64>(idx).map_err(DbError::from),
        }
    }
}

impl FromDbValue for Option<f64> {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        let col_type = row.columns().get(idx).map(|c| c.type_());
        match col_type {
            Some(&PgType::FLOAT4) => row
                .try_get::<_, Option<f32>>(idx)
                .map(|v| v.map(f64::from))
                .map_err(DbError::from),
            _ => row.try_get::<_, Option<f64>>(idx).map_err(DbError::from),
        }
    }
}

impl FromDbValue for bool {
    fn from_sqlite_row(row: &rusqlite::Row<'_>, idx: usize) -> DbResult<Self> {
        Ok(row.get(idx)?)
    }

    fn from_pg_row(row: &PgRow, idx: usize) -> DbResult<Self> {
        let col_type = row.columns().get(idx).map(|c| c.type_());
        match col_type {
            Some(&PgType::BOOL) => row.try_get::<_, bool>(idx).map_err(DbError::from),
            _ => i64::from_pg_row(row, idx).map(|v| v != 0),
        }
    }
}

impl<'a> DbRow<'a> {
    pub fn get<I: DbRowIndex, T: FromDbValue>(&self, idx: I) -> DbResult<T> {
        let i = idx.as_usize();
        match self {
            DbRow::Sqlite(r) => T::from_sqlite_row(r, i),
            DbRow::Postgres(r) => T::from_pg_row(r, i),
        }
    }
}

/// Convert SQLite numbered placeholders (`?1`, `?2`, ...) to PostgreSQL placeholders (`$1`, `$2`, ...),
/// safely skipping single-quoted SQL string literals (including `''` escapes) and preserving
/// multi-byte UTF-8 characters inside and outside quotes (`L2`).
pub fn sql_placeholders_to_postgres(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 8);
    let mut chars = sql.chars().peekable();
    let mut in_single_quote = false;

    while let Some(ch) = chars.next() {
        if in_single_quote {
            out.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    out.push(chars.next().unwrap());
                } else {
                    in_single_quote = false;
                }
            }
            continue;
        }
        if ch == '\'' {
            in_single_quote = true;
            out.push('\'');
            continue;
        }
        if ch == '?' && chars.peek().is_some_and(|c| c.is_ascii_digit()) {
            out.push('$');
            while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                out.push(chars.next().unwrap());
            }
            continue;
        }
        out.push(ch);
    }
    out
}

#[derive(Debug, Clone, Copy)]
pub enum DbTxBehavior {
    #[allow(dead_code)]
    Deferred,
    Immediate,
}

enum PgTxOp {
    Execute {
        sql: String,
        params: Vec<DbValue>,
        reply: std::sync::mpsc::SyncSender<DbResult<usize>>,
    },
    ExecuteBatch {
        sql: String,
        reply: std::sync::mpsc::SyncSender<DbResult<()>>,
    },
    Query {
        sql: String,
        params: Vec<DbValue>,
        reply: std::sync::mpsc::SyncSender<DbResult<Vec<PgRow>>>,
    },
    Commit {
        reply: std::sync::mpsc::SyncSender<DbResult<()>>,
    },
}

/// Synchronous handle to an open PostgreSQL transaction running on [`PgSyncPool`]'s dedicated runtime.
/// Dropping without calling [`Self::commit`] cleanly rolls back the PostgreSQL transaction.
pub struct PgSyncTx {
    tx: tokio_mpsc::UnboundedSender<PgTxOp>,
}

impl PgSyncTx {
    fn execute(&self, sql: &str, params: Vec<DbValue>) -> DbResult<usize> {
        let pg_sql = sql_placeholders_to_postgres(sql);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(PgTxOp::Execute {
                sql: pg_sql,
                params,
                reply: reply_tx,
            })
            .map_err(|_| DbError::Message("postgres transaction worker closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| DbError::Message("postgres transaction worker dropped reply".into()))?
    }

    fn execute_batch(&self, sql: &str) -> DbResult<()> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(PgTxOp::ExecuteBatch {
                sql: sql.to_string(),
                reply: reply_tx,
            })
            .map_err(|_| DbError::Message("postgres transaction worker closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| DbError::Message("postgres transaction worker dropped reply".into()))?
    }

    fn query_rows(&self, sql: &str, params: Vec<DbValue>) -> DbResult<Vec<PgRow>> {
        let pg_sql = sql_placeholders_to_postgres(sql);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(PgTxOp::Query {
                sql: pg_sql,
                params,
                reply: reply_tx,
            })
            .map_err(|_| DbError::Message("postgres transaction worker closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| DbError::Message("postgres transaction worker dropped reply".into()))?
    }

    fn commit(self) -> DbResult<()> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(PgTxOp::Commit { reply: reply_tx })
            .map_err(|_| DbError::Message("postgres transaction worker closed".into()))?;
        reply_rx
            .recv()
            .map_err(|_| DbError::Message("postgres transaction worker dropped reply".into()))?
    }
}

/// Dedicated background Tokio runtime + `deadpool-postgres` pool enabling safe synchronous
/// PostgreSQL access from any caller context (sync, `current_thread`, or `multi_thread`).
pub struct PgSyncPool {
    rt: Option<tokio::runtime::Runtime>,
    pool: Pool,
}

impl Drop for PgSyncPool {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            // Never panic if a `DaemonStore` / `AnvilRuntime` is dropped inside an async context
            // (e.g. `migrate-to-postgres`, tests, or graceful daemon shutdown).
            if tokio::runtime::Handle::try_current().is_ok() {
                rt.shutdown_background();
            } else {
                drop(rt);
            }
        }
    }
}

impl PgSyncPool {
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("PgSyncPool runtime alive")
    }

    pub fn connect(database_url: &str, max_size: usize) -> DbResult<Self> {
        let pg_cfg = PgConfig::from_str(database_url)
            .map_err(|e| DbError::Message(format!("invalid postgres database URL: {e}")))?;
        let mgr_cfg = ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        };
        let mgr = Manager::from_config(pg_cfg, NoTls, mgr_cfg);
        let effective_max = std::env::var("ANVIL_PG_POOL_MAX_SIZE")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(max_size)
            .clamp(4, 32);
        let pool = Pool::builder(mgr)
            .max_size(effective_max)
            .build()
            .map_err(|e| DbError::Message(format!("build postgres pool: {e}")))?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("anvil-pg-sync")
            .enable_all()
            .build()
            .map_err(|e| DbError::Message(format!("spawn postgres sync runtime: {e}")))?;

        // Verify connectivity eagerly on startup so misconfigured URLs fail fast.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let pool_clone = pool.clone();
        rt.spawn(async move {
            let res: DbResult<()> = async {
                let client = pool_clone.get().await?;
                client.simple_query("SELECT 1").await?;
                Ok(())
            }
            .await;
            let _ = tx.send(res);
        });
        rx.recv()
            .map_err(|_| DbError::Message("postgres startup probe aborted".into()))??;

        Ok(Self { rt: Some(rt), pool })
    }

    fn execute(&self, sql: &str, params: Vec<DbValue>) -> DbResult<usize> {
        let pg_sql = sql_placeholders_to_postgres(sql);
        let pool = self.pool.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.rt().spawn(async move {
            let res: DbResult<usize> = async {
                let client = pool.get().await?;
                let stmt = client.prepare_cached(&pg_sql).await?;
                let refs: Vec<&(dyn PgToSql + Sync)> =
                    params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                let n = client.execute(&stmt, &refs).await?;
                Ok(n as usize)
            }
            .await;
            let _ = tx.send(res);
        });
        rx.recv()
            .map_err(|_| DbError::Message("postgres execute task aborted".into()))?
    }

    fn execute_batch(&self, sql: &str) -> DbResult<()> {
        let sql_owned = sql.to_string();
        let pool = self.pool.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.rt().spawn(async move {
            let res: DbResult<()> = async {
                let client = pool.get().await?;
                client.batch_execute(&sql_owned).await?;
                Ok(())
            }
            .await;
            let _ = tx.send(res);
        });
        rx.recv()
            .map_err(|_| DbError::Message("postgres batch_execute task aborted".into()))?
    }

    fn query_rows(&self, sql: &str, params: Vec<DbValue>) -> DbResult<Vec<PgRow>> {
        let pg_sql = sql_placeholders_to_postgres(sql);
        let pool = self.pool.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.rt().spawn(async move {
            let res: DbResult<Vec<PgRow>> = async {
                let client = pool.get().await?;
                let stmt = client.prepare_cached(&pg_sql).await?;
                let refs: Vec<&(dyn PgToSql + Sync)> =
                    params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                let rows = client.query(&stmt, &refs).await?;
                Ok(rows)
            }
            .await;
            let _ = tx.send(res);
        });
        rx.recv()
            .map_err(|_| DbError::Message("postgres query task aborted".into()))?
    }

    fn begin_tx(&self, immediate: bool) -> DbResult<PgSyncTx> {
        let pool = self.pool.clone();
        let (op_tx, mut op_rx) = tokio_mpsc::unbounded_channel::<PgTxOp>();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<DbResult<()>>(1);

        self.rt().spawn(async move {
            let mut client = match pool.get().await {
                Ok(c) => c,
                Err(e) => {
                    let _ = ready_tx.send(Err(DbError::from(e)));
                    return;
                }
            };
            let tx = match client.transaction().await {
                Ok(t) => t,
                Err(e) => {
                    let _ = ready_tx.send(Err(DbError::from(e)));
                    return;
                }
            };
            if immediate {
                if let Err(e) = tx
                    .execute(
                        "SELECT pg_advisory_xact_lock($1)",
                        &[&PG_IMMEDIATE_ADVISORY_LOCK_KEY],
                    )
                    .await
                {
                    let _ = ready_tx.send(Err(DbError::from(e)));
                    return;
                }
            }
            let _ = ready_tx.send(Ok(()));

            while let Some(op) = op_rx.recv().await {
                match op {
                    PgTxOp::Execute { sql, params, reply } => {
                        let res: DbResult<usize> = async {
                            let stmt = tx.prepare_cached(&sql).await?;
                            let refs: Vec<&(dyn PgToSql + Sync)> =
                                params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                            let n = tx.execute(&stmt, &refs).await?;
                            Ok(n as usize)
                        }
                        .await;
                        let _ = reply.send(res);
                    }
                    PgTxOp::ExecuteBatch { sql, reply } => {
                        let res = tx.batch_execute(&sql).await.map_err(DbError::from);
                        let _ = reply.send(res);
                    }
                    PgTxOp::Query { sql, params, reply } => {
                        let res: DbResult<Vec<PgRow>> = async {
                            let stmt = tx.prepare_cached(&sql).await?;
                            let refs: Vec<&(dyn PgToSql + Sync)> =
                                params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                            let rows = tx.query(&stmt, &refs).await?;
                            Ok(rows)
                        }
                        .await;
                        let _ = reply.send(res);
                    }
                    PgTxOp::Commit { reply } => {
                        let res = tx.commit().await.map_err(DbError::from);
                        let _ = reply.send(res);
                        return;
                    }
                }
            }
            // Channel closed without Commit -> dropping `tx` triggers PostgreSQL ROLLBACK.
        });

        ready_rx
            .recv()
            .map_err(|_| DbError::Message("postgres begin_tx aborted".into()))??;
        Ok(PgSyncTx { tx: op_tx })
    }
}

#[derive(Clone)]
pub enum DbBackend {
    Sqlite(Arc<Mutex<rusqlite::Connection>>),
    Postgres(Arc<PgSyncPool>),
}

impl DbBackend {
    pub fn is_postgres(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    /// Borrow the underlying PostgreSQL connection pool (if backed by PostgreSQL) so multi-store
    /// atomic operations such as `replace_runtime_state_locked` can run inside a single SQL
    /// transaction (`H1`).
    pub fn postgres_pool(&self) -> Option<&Pool> {
        match self {
            Self::Postgres(pg) => Some(&pg.pool),
            Self::Sqlite(_) => None,
        }
    }

    pub fn with_conn<F, R>(&self, f: F) -> crate::error::Result<R>
    where
        F: FnOnce(&mut DbConn<'_>) -> crate::error::Result<R>,
    {
        match self {
            DbBackend::Sqlite(conn) => {
                let mut guard = conn.lock().map_err(|_| {
                    crate::error::RuntimeError::Storage("daemon store mutex poisoned".to_string())
                })?;
                let mut db_conn = DbConn::Sqlite(&mut guard);
                f(&mut db_conn)
            }
            DbBackend::Postgres(pool) => {
                let mut db_conn = DbConn::Postgres(pool);
                f(&mut db_conn)
            }
        }
    }
}

/// Run an async preflight (e.g. `PostgresHistoryStore` + `PostgresProjectStore` table replacement)
/// and a synchronous `DbTx` closure (e.g. `DaemonStore` runtime-table replacement) inside ONE
/// single PostgreSQL ACID transaction guarded by `pg_advisory_xact_lock` (`H1`).
///
/// If either `preflight` or `sync_body` returns `Err(...)` (or panics/drops without committing),
/// PostgreSQL automatically rolls back every table mutated across all stores!
pub async fn run_combined_pg_tx<F, G, R>(
    pool: &Pool,
    immediate: bool,
    preflight: F,
    sync_body: G,
) -> crate::error::Result<R>
where
    F: for<'a> FnOnce(
        &'a tokio_postgres::Transaction<'a>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = crate::error::Result<()>> + Send + 'a>,
    >,
    G: FnOnce(DbTx<'static>) -> crate::error::Result<R> + Send + 'static,
    R: Send + 'static,
{
    let mut client = pool
        .get()
        .await
        .map_err(|e| crate::error::RuntimeError::Storage(format!("postgres pool checkout: {e}")))?;
    let tx = client
        .transaction()
        .await
        .map_err(|e| crate::error::RuntimeError::Storage(format!("postgres begin tx: {e}")))?;
    if immediate {
        tx.execute(
            "SELECT pg_advisory_xact_lock($1)",
            &[&PG_IMMEDIATE_ADVISORY_LOCK_KEY],
        )
        .await
        .map_err(|e| {
            crate::error::RuntimeError::Storage(format!("postgres advisory lock: {e}"))
        })?;
    }

    preflight(&tx).await?;

    let (op_tx, mut op_rx) = tokio_mpsc::unbounded_channel::<PgTxOp>();
    let sync_handle = tokio::task::spawn_blocking(move || {
        sync_body(DbTx::Postgres(PgSyncTx { tx: op_tx }))
    });

    let mut committed = false;
    while let Some(op) = op_rx.recv().await {
        match op {
            PgTxOp::Execute { sql, params, reply } => {
                let res: DbResult<usize> = async {
                    let stmt = tx.prepare_cached(&sql).await?;
                    let refs: Vec<&(dyn PgToSql + Sync)> =
                        params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                    let n = tx.execute(&stmt, &refs).await?;
                    Ok(n as usize)
                }
                .await;
                let _ = reply.send(res);
            }
            PgTxOp::ExecuteBatch { sql, reply } => {
                let res = tx.batch_execute(&sql).await.map_err(DbError::from);
                let _ = reply.send(res);
            }
            PgTxOp::Query { sql, params, reply } => {
                let res: DbResult<Vec<PgRow>> = async {
                    let stmt = tx.prepare_cached(&sql).await?;
                    let refs: Vec<&(dyn PgToSql + Sync)> =
                        params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                    let rows = tx.query(&stmt, &refs).await?;
                    Ok(rows)
                }
                .await;
                let _ = reply.send(res);
            }
            PgTxOp::Commit { reply } => {
                let res = tx.commit().await.map_err(DbError::from);
                committed = res.is_ok();
                let _ = reply.send(res);
                break;
            }
        }
    }

    let body_res = sync_handle.await.map_err(|e| {
        crate::error::RuntimeError::Storage(format!("combined postgres tx worker failed: {e}"))
    })?;
    match body_res {
        Ok(val) => {
            if !committed {
                return Err(crate::error::RuntimeError::Storage(
                    "combined postgres transaction ended without commit".to_string(),
                ));
            }
            Ok(val)
        }
        Err(err) => Err(err),
    }
}

pub enum DbConn<'a> {
    Sqlite(&'a mut rusqlite::Connection),
    Postgres(&'a PgSyncPool),
}

impl<'a> DbConn<'a> {
    pub fn execute<P: IntoDbParams>(&self, sql: &str, params: P) -> DbResult<usize> {
        let vals = params.into_db_params();
        match self {
            DbConn::Sqlite(conn) => {
                let n = conn.execute(sql, rusqlite::params_from_iter(vals.iter()))?;
                Ok(n)
            }
            DbConn::Postgres(pool) => pool.execute(sql, vals),
        }
    }

    pub fn execute_batch(&self, sql: &str) -> DbResult<()> {
        match self {
            DbConn::Sqlite(conn) => Ok(conn.execute_batch(sql)?),
            DbConn::Postgres(pool) => pool.execute_batch(sql),
        }
    }

    pub fn query_row<T, P, F>(&self, sql: &str, params: P, f: F) -> DbResult<T>
    where
        P: IntoDbParams,
        F: FnOnce(&DbRow<'_>) -> DbResult<T>,
    {
        let vals = params.into_db_params();
        match self {
            DbConn::Sqlite(conn) => {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(vals.iter()))?;
                if let Some(row) = rows.next()? {
                    let wrapped = DbRow::Sqlite(row);
                    f(&wrapped)
                } else {
                    Err(DbError::QueryReturnedNoRows)
                }
            }
            DbConn::Postgres(pool) => {
                let rows = pool.query_rows(sql, vals)?;
                let Some(first) = rows.first() else {
                    return Err(DbError::QueryReturnedNoRows);
                };
                let wrapped = DbRow::Postgres(first);
                f(&wrapped)
            }
        }
    }

    pub fn prepare(&self, sql: &str) -> DbResult<DbStmt<'_>> {
        match self {
            DbConn::Sqlite(conn) => Ok(DbStmt::Sqlite(conn.prepare(sql)?)),
            DbConn::Postgres(pool) => Ok(DbStmt::PostgresConn {
                pool,
                sql: sql.to_string(),
            }),
        }
    }

    #[allow(dead_code)]
    pub fn transaction(&mut self) -> DbResult<DbTx<'_>> {
        self.transaction_with_behavior(DbTxBehavior::Deferred)
    }

    pub fn transaction_with_behavior(&mut self, behavior: DbTxBehavior) -> DbResult<DbTx<'_>> {
        match self {
            DbConn::Sqlite(conn) => {
                let b = match behavior {
                    DbTxBehavior::Deferred => rusqlite::TransactionBehavior::Deferred,
                    DbTxBehavior::Immediate => rusqlite::TransactionBehavior::Immediate,
                };
                Ok(DbTx::Sqlite(conn.transaction_with_behavior(b)?))
            }
            DbConn::Postgres(pool) => {
                let immediate = matches!(behavior, DbTxBehavior::Immediate);
                Ok(DbTx::Postgres(pool.begin_tx(immediate)?))
            }
        }
    }
}

pub enum DbTx<'a> {
    Sqlite(rusqlite::Transaction<'a>),
    Postgres(PgSyncTx),
}

impl<'a> DbTx<'a> {
    pub fn execute<P: IntoDbParams>(&self, sql: &str, params: P) -> DbResult<usize> {
        let vals = params.into_db_params();
        match self {
            DbTx::Sqlite(tx) => Ok(tx.execute(sql, rusqlite::params_from_iter(vals.iter()))?),
            DbTx::Postgres(tx) => tx.execute(sql, vals),
        }
    }

    #[allow(dead_code)]
    pub fn execute_batch(&self, sql: &str) -> DbResult<()> {
        match self {
            DbTx::Sqlite(tx) => Ok(tx.execute_batch(sql)?),
            DbTx::Postgres(tx) => tx.execute_batch(sql),
        }
    }

    pub fn query_row<T, P, F>(&self, sql: &str, params: P, f: F) -> DbResult<T>
    where
        P: IntoDbParams,
        F: FnOnce(&DbRow<'_>) -> DbResult<T>,
    {
        let vals = params.into_db_params();
        match self {
            DbTx::Sqlite(tx) => {
                let mut stmt = tx.prepare(sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(vals.iter()))?;
                if let Some(row) = rows.next()? {
                    let wrapped = DbRow::Sqlite(row);
                    f(&wrapped)
                } else {
                    Err(DbError::QueryReturnedNoRows)
                }
            }
            DbTx::Postgres(tx) => {
                let rows = tx.query_rows(sql, vals)?;
                let Some(first) = rows.first() else {
                    return Err(DbError::QueryReturnedNoRows);
                };
                let wrapped = DbRow::Postgres(first);
                f(&wrapped)
            }
        }
    }

    pub fn prepare(&self, sql: &str) -> DbResult<DbStmt<'_>> {
        match self {
            DbTx::Sqlite(tx) => Ok(DbStmt::Sqlite(tx.prepare(sql)?)),
            DbTx::Postgres(tx) => Ok(DbStmt::PostgresTx {
                tx,
                sql: sql.to_string(),
            }),
        }
    }

    pub fn commit(self) -> DbResult<()> {
        match self {
            DbTx::Sqlite(tx) => Ok(tx.commit()?),
            DbTx::Postgres(tx) => tx.commit(),
        }
    }
}

/// Shared query/execute interface implemented by both [`DbConn`] and [`DbTx`].
pub trait DbExec {
    fn execute_db<P: IntoDbParams>(&self, sql: &str, params: P) -> DbResult<usize>;
    fn query_row_db<T, P, F>(&self, sql: &str, params: P, f: F) -> DbResult<T>
    where
        P: IntoDbParams,
        F: FnOnce(&DbRow<'_>) -> DbResult<T>;
}

impl DbExec for DbConn<'_> {
    fn execute_db<P: IntoDbParams>(&self, sql: &str, params: P) -> DbResult<usize> {
        self.execute(sql, params)
    }

    fn query_row_db<T, P, F>(&self, sql: &str, params: P, f: F) -> DbResult<T>
    where
        P: IntoDbParams,
        F: FnOnce(&DbRow<'_>) -> DbResult<T>,
    {
        self.query_row(sql, params, f)
    }
}

impl DbExec for DbTx<'_> {
    fn execute_db<P: IntoDbParams>(&self, sql: &str, params: P) -> DbResult<usize> {
        self.execute(sql, params)
    }

    fn query_row_db<T, P, F>(&self, sql: &str, params: P, f: F) -> DbResult<T>
    where
        P: IntoDbParams,
        F: FnOnce(&DbRow<'_>) -> DbResult<T>,
    {
        self.query_row(sql, params, f)
    }
}

pub enum DbStmt<'a> {
    Sqlite(rusqlite::Statement<'a>),
    PostgresConn {
        pool: &'a PgSyncPool,
        sql: String,
    },
    PostgresTx {
        tx: &'a PgSyncTx,
        sql: String,
    },
}

impl<'a> DbStmt<'a> {
    pub fn execute<P: IntoDbParams>(&mut self, params: P) -> DbResult<usize> {
        let vals = params.into_db_params();
        match self {
            DbStmt::Sqlite(stmt) => Ok(stmt.execute(rusqlite::params_from_iter(vals.iter()))?),
            DbStmt::PostgresConn { pool, sql } => pool.execute(sql, vals),
            DbStmt::PostgresTx { tx, sql } => tx.execute(sql, vals),
        }
    }

    pub fn query_map<T, P, F>(
        &mut self,
        params: P,
        mut f: F,
    ) -> DbResult<std::vec::IntoIter<DbResult<T>>>
    where
        P: IntoDbParams,
        F: FnMut(&DbRow<'_>) -> DbResult<T>,
    {
        let vals = params.into_db_params();
        match self {
            DbStmt::Sqlite(stmt) => {
                let mut rows = stmt.query(rusqlite::params_from_iter(vals.iter()))?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    let wrapped = DbRow::Sqlite(row);
                    out.push(f(&wrapped));
                }
                Ok(out.into_iter())
            }
            DbStmt::PostgresConn { pool, sql } => {
                let rows = pool.query_rows(sql, vals)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in &rows {
                    let wrapped = DbRow::Postgres(row);
                    out.push(f(&wrapped));
                }
                Ok(out.into_iter())
            }
            DbStmt::PostgresTx { tx, sql } => {
                let rows = tx.query_rows(sql, vals)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in &rows {
                    let wrapped = DbRow::Postgres(row);
                    out.push(f(&wrapped));
                }
                Ok(out.into_iter())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sql_placeholders_to_postgres;

    #[test]
    fn translates_numbered_placeholders_without_touching_string_literals() {
        let sql = "SELECT * FROM t WHERE a = ?1 AND b = 'literal ?2 ''quoted ?3''' AND c = ?12";
        assert_eq!(
            sql_placeholders_to_postgres(sql),
            "SELECT * FROM t WHERE a = $1 AND b = 'literal ?2 ''quoted ?3''' AND c = $12"
        );
    }

    #[test]
    fn preserves_bare_question_marks_without_digits() {
        let sql = "SELECT 'what?' FROM t WHERE id = ?1";
        assert_eq!(
            sql_placeholders_to_postgres(sql),
            "SELECT 'what?' FROM t WHERE id = $1"
        );
    }

    #[test]
    fn phase_d_l2_m9_utf8_sql_placeholders_and_checked_int_casts() {
        use tokio_postgres::types::private::BytesMut;
        use tokio_postgres::types::{ToSql, Type};

        // L2: Multi-byte UTF-8 inside single-quoted string literals must never be corrupted.
        let sql = "SELECT 'café ?1 🚀 ''it''s ?2''', ?1, ?2";
        assert_eq!(
            sql_placeholders_to_postgres(sql),
            "SELECT 'café ?1 🚀 ''it''s ?2''', $1, $2"
        );

        // M9: Out-of-range i64 must return Err for INT4 and INT2 instead of silent `as i32` truncation.
        let mut buf = BytesMut::new();
        assert!(
            super::DbValue::Int(i64::MAX)
                .to_sql(&Type::INT4, &mut buf)
                .is_err(),
            "M9: i64::MAX must fail INT4 conversion instead of silently truncating"
        );
        assert!(
            super::DbValue::Int(i64::MAX)
                .to_sql(&Type::INT2, &mut buf)
                .is_err(),
            "M9: i64::MAX must fail INT2 conversion instead of silently truncating"
        );
        assert!(
            super::DbValue::Int(42)
                .to_sql(&Type::INT4, &mut buf)
                .is_ok(),
            "M9: in-range i64 must succeed INT4 conversion"
        );
    }
}

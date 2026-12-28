//! Verified SQLite -> PostgreSQL migration tool (`anvil-agentd migrate-to-postgres`).
//!
//! Reads all 42 persisted tables from `messages.db` (2), `projects.db` (11), and `daemon.db` (29)
//! in read-only mode (leaving the original SQLite files untouched as backups), streams them into
//! PostgreSQL in batched transactions, synchronizes PostgreSQL identity sequences, and verifies
//! exact per-table row counts across every single table.

use std::collections::HashSet;
use std::error::Error as StdError;
use std::path::{Path, PathBuf};

use anvil_messages::PostgresHistoryStore;
use anvil_projects::PostgresProjectStore;
use anvil_runtime::DaemonStore;
use rusqlite::types::Value as SqliteValue;
use rusqlite::{Connection, OpenFlags};
use tokio_postgres::types::private::BytesMut;
use tokio_postgres::types::{IsNull, ToSql, Type};

#[derive(Debug, Clone)]
pub struct MigrateToPostgresOptions {
    pub data_dir: PathBuf,
    pub database_url: String,
    pub truncate_first: bool,
    pub batch_size: usize,
    pub allow_live: bool,
}

#[derive(Debug, Clone)]
pub struct TableMigrationReport {
    pub source_db: &'static str,
    pub table: &'static str,
    pub sqlite_rows: u64,
    pub postgres_rows_before: u64,
    pub postgres_rows: u64,
    pub copied_rows: u64,
}

#[derive(Debug, Clone)]
pub struct MigrationReport {
    pub tables: Vec<TableMigrationReport>,
    pub total_sqlite_rows: u64,
    pub total_postgres_rows: u64,
}

struct TableSpec {
    source_db: &'static str,
    table: &'static str,
    columns: &'static [&'static str],
}

/// Canonical manifest of all 42 Anvil control-plane tables across `messages.db` (2),
/// `projects.db` (11), and `daemon.db` (29).
const ALL_TABLES: &[TableSpec] = &[
    // --- messages.db (2) ---
    TableSpec {
        source_db: "messages.db",
        table: "history_messages",
        columns: &[
            "seq",
            "id",
            "sender",
            "content",
            "created_at",
            "metadata_json",
            "destination",
        ],
    },
    TableSpec {
        source_db: "messages.db",
        table: "chat_stacks",
        columns: &["destination", "title", "created_at", "updated_at"],
    },
    // --- projects.db (11) ---
    TableSpec {
        source_db: "projects.db",
        table: "projects",
        columns: &[
            "id",
            "name",
            "aliases_json",
            "summary",
            "repo_path",
            "properties_json",
            "stack_revision",
            "default_agent",
            "created_at",
            "updated_at",
            "last_active_at",
        ],
    },
    TableSpec {
        source_db: "projects.db",
        table: "project_leases",
        columns: &[
            "project_id",
            "lease_id",
            "thread_id",
            "worker_id",
            "harness_kind",
            "stack_revision",
            "claimed_work_ids_json",
            "state",
            "negotiation_round",
            "baseline_git_head",
            "note",
            "role",
            "owned_paths_json",
            "worktree_path",
            "access",
            "skills_json",
            "context_policy",
            "created_at",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "projects.db",
        table: "project_agent_profiles",
        columns: &["project_id", "profile_id", "profile_json", "updated_at"],
    },
    TableSpec {
        source_db: "projects.db",
        table: "harness_events",
        columns: &[
            "project_id",
            "seq",
            "thread_id",
            "worker_id",
            "harness_kind",
            "lease_id",
            "stack_revision",
            "event_type",
            "summary",
            "raw_json",
            "timestamp",
        ],
    },
    TableSpec {
        source_db: "projects.db",
        table: "project_threads",
        columns: &[
            "project_id",
            "thread_id",
            "worker_id",
            "harness_kind",
            "session_ref",
            "model",
            "requested_model",
            "effective_permissions_json",
            "ownership",
            "status",
            "active_tool",
            "active_turn_id",
            "provider_backoff_json",
            "paired_state_json",
            "cursor",
            "rolling_summary",
            "active_work_ids_json",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "projects.db",
        table: "work_item_counters",
        columns: &["project_id", "next_seq"],
    },
    TableSpec {
        source_db: "projects.db",
        table: "work_items",
        columns: &[
            "project_id",
            "id",
            "seq",
            "title",
            "prompt",
            "status",
            "priority",
            "agent_name",
            "origin",
            "required_harness",
            "required_model",
            "source_message_ids_json",
            "steering_notes_json",
            "progress_note",
            "result_summary",
            "metadata_json",
            "created_at",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "projects.db",
        table: "scheduled_tasks",
        columns: &["id", "project_id", "task_json", "updated_at"],
    },
    TableSpec {
        source_db: "projects.db",
        table: "composable_contexts",
        columns: &["id", "context_json", "updated_at"],
    },
    TableSpec {
        source_db: "projects.db",
        table: "project_watermarks",
        columns: &["project_id", "last_drained_work_id", "updated_at"],
    },
    TableSpec {
        source_db: "projects.db",
        table: "project_artifacts",
        columns: &[
            "project_id",
            "artifact_id",
            "artifact_json",
            "created_at",
            "updated_at",
            "purged_at",
            "viewed_at",
        ],
    },
    // --- daemon.db (29) ---
    TableSpec {
        source_db: "daemon.db",
        table: "cluster_meta",
        columns: &["key", "value"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "daemon_events",
        columns: &[
            "seq",
            "term",
            "origin_node",
            "topic",
            "destination",
            "event_kind",
            "envelope_json",
            "created_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "idempotency_keys",
        columns: &["key", "response_json", "created_at"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "pending_replies",
        columns: &[
            "message_id",
            "seq",
            "destination",
            "project_id",
            "kind",
            "title",
            "content",
            "question",
            "choices_json",
            "created_at",
            "resolved",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "question_prompts",
        columns: &[
            "prompt_id",
            "message_id",
            "destination",
            "project_id",
            "status",
            "prompt_json",
            "created_at",
            "updated_at",
            "topic_key",
            "fingerprint",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "paired_devices",
        columns: &[
            "device_id",
            "label",
            "surface_json",
            "token_hash",
            "scopes_json",
            "created_at",
            "last_used_at",
            "expires_at",
            "revoked_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "pairing_codes",
        columns: &[
            "code",
            "label",
            "surface_json",
            "scopes_json",
            "expires_at",
            "claimed_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "notification_hooks",
        columns: &["hook_id", "config_json", "created_at"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "global_goals",
        columns: &["id", "goal_json", "updated_at"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "goal_dispatches",
        columns: &[
            "id",
            "goal_id",
            "status",
            "execute_at",
            "dispatch_json",
            "created_at",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "quota_usage_samples",
        columns: &[
            "id",
            "date_utc",
            "sampled_at",
            "provider",
            "window_id",
            "window_kind",
            "remaining_percent",
            "used_percent",
            "resets_at",
            "reset_after_secs",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "quota_daily_rollup",
        columns: &[
            "date_utc",
            "provider",
            "window_id",
            "window_kind",
            "samples_count",
            "min_remaining",
            "max_remaining",
            "last_remaining",
            "estimated_used_delta",
            "resets_detected",
            "latest_resets_at",
            "latest_reset_after_secs",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "model_daily_usage",
        columns: &[
            "date_utc",
            "provider",
            "harness",
            "model",
            "runs_count",
            "input_tokens",
            "output_tokens",
            "cached_input_tokens",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "project_daily_usage",
        columns: &[
            "date_utc",
            "project_id",
            "runs_count",
            "input_tokens",
            "output_tokens",
            "cached_input_tokens",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "usage_event_sources",
        columns: &[
            "seq",
            "term",
            "usage_key",
            "date_utc",
            "counted",
            "contribution_json",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "recorded_usage_events",
        columns: &["usage_key", "date_utc"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "execution_spans",
        columns: &[
            "span_id",
            "building_id",
            "project_id",
            "work_item_id",
            "burst_id",
            "status",
            "started_at",
            "span_json",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "execution_checkpoints",
        columns: &[
            "checkpoint_id",
            "project_id",
            "status",
            "created_at",
            "checkpoint_json",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "interventions",
        columns: &[
            "intervention_id",
            "project_id",
            "created_at",
            "intervention_json",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "placement_decisions",
        columns: &[
            "decision_id",
            "project_id",
            "chosen_node_id",
            "created_at",
            "decision_json",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "burst_traces",
        columns: &["burst_id", "clauses_json", "routes_json", "updated_at"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "workspace_sync_conflicts",
        columns: &["conflict_id", "project_id", "detected_at", "conflict_json"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "completion_notifications",
        columns: &[
            "dedup_key",
            "project_id",
            "work_item_id",
            "message_id",
            "delivered_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "inbox_dismissals",
        columns: &["entry_id", "fingerprint", "expires_at", "dismissed_at"],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "watcher_cooldowns",
        columns: &[
            "watcher_id",
            "scope_key",
            "fingerprint",
            "notified_at",
            "cooldown_until",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "inbox_curation_decisions",
        columns: &[
            "entry_id",
            "fingerprint",
            "decision_kind",
            "canonical_entry_id",
            "group_key",
            "override_title",
            "override_summary",
            "override_severity",
            "operator_brief_json",
            "original_title",
            "original_category",
            "project_id",
            "reason",
            "law_id",
            "curated_by",
            "expires_at",
            "user_restored",
            "created_at",
            "updated_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "specialist_report_handoffs",
        columns: &[
            "delivery_id",
            "project_id",
            "packet_json",
            "quota_dispatch_id",
            "status",
            "created_at",
            "updated_at",
            "delivered_at",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "device_push_tokens",
        columns: &[
            "device_id",
            "device_label",
            "platform",
            "push_token",
            "bundle_id",
            "environment",
            "preferences_json",
            "registered_at",
            "updated_at",
            "last_pushed_at",
            "last_error",
            "invalidated_at",
            "last_badge_count",
        ],
    },
    TableSpec {
        source_db: "daemon.db",
        table: "inbox_push_receipts",
        columns: &[
            "receipt_key",
            "device_id",
            "entry_id",
            "fingerprint",
            "pushed_at",
        ],
    },
];

/// Dynamically typed SQLite cell value implementing `tokio_postgres::types::ToSql` cleanly across
/// Postgres `TEXT`, `INT8`, `INT4`, `FLOAT8`, and `NULL` columns.
#[derive(Debug, Clone)]
enum CellValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
}

impl From<SqliteValue> for CellValue {
    fn from(v: SqliteValue) -> Self {
        match v {
            SqliteValue::Null => Self::Null,
            SqliteValue::Integer(i) => Self::Int(i),
            SqliteValue::Real(f) => Self::Float(f),
            SqliteValue::Text(s) => {
                if s.as_bytes().contains(&0) {
                    Self::Text(s.replace('\0', ""))
                } else {
                    Self::Text(s)
                }
            }
            SqliteValue::Blob(b) => {
                let s = String::from_utf8_lossy(&b);
                if s.as_bytes().contains(&0) {
                    Self::Text(s.replace('\0', ""))
                } else {
                    Self::Text(s.into_owned())
                }
            }
        }
    }
}

impl ToSql for CellValue {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn StdError + Sync + Send>> {
        match self {
            CellValue::Null => Ok(IsNull::Yes),
            CellValue::Int(v) => match *ty {
                Type::INT4 => {
                    let narrowed = i32::try_from(*v)
                        .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?;
                    narrowed.to_sql(ty, out)
                }
                Type::INT2 => {
                    let narrowed = i16::try_from(*v)
                        .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?;
                    narrowed.to_sql(ty, out)
                }
                Type::FLOAT8 => (*v as f64).to_sql(ty, out),
                Type::FLOAT4 => (*v as f32).to_sql(ty, out),
                Type::BOOL => (*v != 0).to_sql(ty, out),
                Type::TEXT | Type::VARCHAR => v.to_string().to_sql(ty, out),
                _ => v.to_sql(ty, out),
            },
            CellValue::Float(v) => match *ty {
                Type::FLOAT4 => (*v as f32).to_sql(ty, out),
                Type::INT8 => (*v as i64).to_sql(ty, out),
                Type::INT4 => (*v as i32).to_sql(ty, out),
                Type::TEXT | Type::VARCHAR => v.to_string().to_sql(ty, out),
                _ => v.to_sql(ty, out),
            },
            CellValue::Text(s) => match *ty {
                Type::INT8 => s
                    .trim()
                    .parse::<i64>()
                    .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?
                    .to_sql(ty, out),
                Type::INT4 => s
                    .trim()
                    .parse::<i32>()
                    .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?
                    .to_sql(ty, out),
                Type::FLOAT8 => s
                    .trim()
                    .parse::<f64>()
                    .map_err(|e| Box::new(e) as Box<dyn StdError + Sync + Send>)?
                    .to_sql(ty, out),
                _ => s.to_sql(ty, out),
            },
        }
    }

    fn accepts(ty: &Type) -> bool {
        matches!(
            *ty,
            Type::TEXT
                | Type::VARCHAR
                | Type::BPCHAR
                | Type::UNKNOWN
                | Type::INT8
                | Type::INT4
                | Type::INT2
                | Type::FLOAT8
                | Type::FLOAT4
                | Type::BOOL
                | Type::JSON
                | Type::JSONB
        )
    }

    tokio_postgres::types::to_sql_checked!();
}

/// Redact password from a `postgres://user:pass@host/db` URL for safe logging.
pub fn redact_database_url(raw: &str) -> String {
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let rest = &raw[scheme_end + 3..];
    let Some(at_pos) = rest.find('@') else {
        return raw.to_string();
    };
    let userinfo = &rest[..at_pos];
    let host_part = &rest[at_pos + 1..];
    let redacted_user = match userinfo.find(':') {
        Some(colon) => format!("{}:****", &userinfo[..colon]),
        None => userinfo.to_string(),
    };
    format!("{}://{}@{}", &raw[..scheme_end], redacted_user, host_part)
}

fn pid_is_running(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn check_daemon_not_running(data_dir: &Path) -> Result<(), String> {
    let pid_file = data_dir.join("anvil-agentd.pid");
    let Ok(raw) = std::fs::read_to_string(&pid_file) else {
        return Ok(());
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return Ok(());
    };
    if pid_is_running(pid) {
        return Err(format!(
            "anvil-agentd (PID {pid}) appears to be running against {}. Stop it first (`systemctl --user stop anvil-agentd.service` or `anvil-agentd stop`) for a consistent snapshot, or pass `--allow-live` to override.",
            data_dir.display()
        ));
    }
    Ok(())
}

/// Run the full 42-table SQLite -> PostgreSQL migration and verify row counts.
pub async fn run_sqlite_to_postgres_migration(
    opts: MigrateToPostgresOptions,
) -> Result<MigrationReport, String> {
    if !opts.allow_live {
        check_daemon_not_running(&opts.data_dir)?;
    }

    let batch_size = opts.batch_size.clamp(50, 5_000);
    let safe_url = redact_database_url(&opts.database_url);
    println!(
        "Initializing PostgreSQL schema ({} tables) at {}...",
        ALL_TABLES.len(),
        safe_url
    );

    // 1. Initialize all 42 tables & indexes via the canonical store constructors.
    let pg_pool = anvil_messages::store::postgres::build_pg_pool(&opts.database_url, 8)
        .map_err(|e| format!("connect postgres pool: {e}"))?;
    let history_pg = PostgresHistoryStore::from_pool(pg_pool.clone())
        .await
        .map_err(|e| format!("init postgres history schema: {e}"))?;
    let _projects_pg = PostgresProjectStore::from_pool(pg_pool.clone())
        .await
        .map_err(|e| format!("init postgres project schema: {e}"))?;
    let daemon_pg = DaemonStore::open_postgres(&opts.database_url)
        .map_err(|e| format!("init postgres daemon schema: {e}"))?;

    // 1b. Verify PostgreSQL schema parity across all 42 tables & columns BEFORE migrating (`M4`).
    verify_postgres_schema_parity(&pg_pool).await?;

    // 2 & 3. Run optional `--truncate` AND all 42-table inserts inside ONE PostgreSQL transaction
    //        (`M9`) so any mid-migration failure rolls back cleanly without wiping target data.
    //        Also read each SQLite DB inside a `BEGIN DEFERRED` read snapshot for point-in-time parity.
    let mut pg_client = pg_pool
        .get()
        .await
        .map_err(|e| format!("checkout postgres conn for migration tx: {e}"))?;
    let pg_tx = pg_client
        .transaction()
        .await
        .map_err(|e| format!("begin postgres migration tx: {e}"))?;

    if opts.truncate_first {
        println!(
            "Clearing all {} PostgreSQL tables transactionally (--truncate)...",
            ALL_TABLES.len()
        );
        for spec in ALL_TABLES {
            pg_tx
                .execute(&format!("DELETE FROM {}", spec.table), &[])
                .await
                .map_err(|e| format!("clear postgres table {}: {e}", spec.table))?;
        }
    }

    let mut reports = Vec::with_capacity(ALL_TABLES.len());
    let mut total_sqlite_rows = 0u64;
    let mut total_postgres_rows = 0u64;

    for db_name in ["messages.db", "projects.db", "daemon.db"] {
        let db_path = opts.data_dir.join(db_name);
        let specs: Vec<&TableSpec> = ALL_TABLES
            .iter()
            .filter(|t| t.source_db == db_name)
            .collect();

        if !db_path.exists() {
            println!("Skipping {db_name} (not found at {})", db_path.display());
            for spec in specs {
                let pg_count = count_pg_rows_tx(&pg_tx, spec.table).await?;
                total_postgres_rows += pg_count;
                reports.push(TableMigrationReport {
                    source_db: spec.source_db,
                    table: spec.table,
                    sqlite_rows: 0,
                    postgres_rows_before: pg_count,
                    postgres_rows: pg_count,
                    copied_rows: 0,
                });
            }
            continue;
        }

        let sq_conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open {} read-only: {e}", db_path.display()))?;
        let _ = sq_conn.pragma_update(None, "busy_timeout", 5000i64);
        sq_conn
            .execute_batch("BEGIN DEFERRED")
            .map_err(|e| format!("begin sqlite read snapshot {}: {e}", db_path.display()))?;

        for spec in specs {
            let report = migrate_single_table(
                &sq_conn,
                &pg_tx,
                spec,
                batch_size,
                opts.truncate_first,
            )
            .await?;
            println!(
                "  [{:<11}] {:<28} sqlite={:<8} postgres={:<8} copied={}",
                report.source_db,
                report.table,
                report.sqlite_rows,
                report.postgres_rows,
                report.copied_rows
            );
            total_sqlite_rows += report.sqlite_rows;
            total_postgres_rows += report.postgres_rows;
            reports.push(report);
        }
        let _ = sq_conn.execute_batch("ROLLBACK");
    }

    pg_tx
        .commit()
        .await
        .map_err(|e| format!("commit postgres migration tx: {e}"))?;
    drop(pg_client);

    // 4. Synchronize identity sequences so subsequent inserts never collide with imported IDs.
    history_pg
        .sync_sequence()
        .await
        .map_err(|e| format!("sync history_messages sequence: {e}"))?;
    daemon_pg
        .sync_postgres_sequences()
        .map_err(|e| format!("sync daemon_store sequences: {e}"))?;

    // 5. Final strict verification pass across all 42 tables (`M4`: eliminate false-positive
    //    checks where pre-existing rows or silent ON CONFLICT drops masked missing rows).
    let mut mismatches = Vec::new();
    for r in &reports {
        if opts.truncate_first {
            if r.postgres_rows != r.sqlite_rows || r.copied_rows != r.sqlite_rows {
                mismatches.push(format!(
                    "{}: sqlite={} copied={} postgres={} (expected exact equality after --truncate)",
                    r.table, r.sqlite_rows, r.copied_rows, r.postgres_rows
                ));
            }
        } else {
            let expected_after = r.postgres_rows_before.saturating_add(r.copied_rows);
            if r.postgres_rows != expected_after {
                mismatches.push(format!(
                    "{}: postgres_before={} + copied={} != postgres_after={}",
                    r.table, r.postgres_rows_before, r.copied_rows, r.postgres_rows
                ));
            }
            if r.postgres_rows < r.sqlite_rows {
                mismatches.push(format!(
                    "{}: sqlite={} > postgres={}",
                    r.table, r.sqlite_rows, r.postgres_rows
                ));
            }
            let skipped = r.sqlite_rows.saturating_sub(r.copied_rows);
            if skipped > r.postgres_rows_before {
                mismatches.push(format!(
                    "{}: skipped {} rows via ON CONFLICT but postgres only had {} pre-existing rows",
                    r.table, skipped, r.postgres_rows_before
                ));
            }
        }
    }
    if !mismatches.is_empty() {
        return Err(format!(
            "PostgreSQL migration row-count verification failed: {}",
            mismatches.join("; ")
        ));
    }

    Ok(MigrationReport {
        tables: reports,
        total_sqlite_rows,
        total_postgres_rows,
    })
}

/// Verify that every table and every expected column in [`ALL_TABLES`] exists in PostgreSQL's
/// `information_schema.columns` so SQLite/Postgres schema drift fails loudly before migration (`M4`).
pub async fn verify_postgres_schema_parity(pool: &deadpool_postgres::Pool) -> Result<(), String> {
    let client = pool
        .get()
        .await
        .map_err(|e| format!("pg conn for schema parity check: {e}"))?;
    let rows = client
        .query(
            "SELECT table_name, column_name
             FROM information_schema.columns
             WHERE table_schema = current_schema()",
            &[],
        )
        .await
        .map_err(|e| format!("query postgres information_schema.columns: {e}"))?;
    let mut pg_cols: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    for row in rows {
        let t: String = row.get(0);
        let c: String = row.get(1);
        pg_cols.entry(t).or_default().insert(c);
    }

    let mut drift = Vec::new();
    for spec in ALL_TABLES {
        let Some(present) = pg_cols.get(spec.table) else {
            drift.push(format!("missing postgres table '{}'", spec.table));
            continue;
        };
        for col in spec.columns {
            if !present.contains(*col) {
                drift.push(format!("missing postgres column '{}.{}'", spec.table, col));
            }
        }
    }
    if !drift.is_empty() {
        return Err(format!(
            "PostgreSQL schema parity check failed: {}",
            drift.join("; ")
        ));
    }
    Ok(())
}

async fn count_pg_rows_tx(
    tx: &tokio_postgres::Transaction<'_>,
    table: &str,
) -> Result<u64, String> {
    let row = tx
        .query_one(&format!("SELECT COUNT(*) FROM {table}"), &[])
        .await
        .map_err(|e| format!("count postgres {table}: {e}"))?;
    let cnt: i64 = row.get(0);
    Ok(cnt.max(0) as u64)
}

async fn migrate_single_table(
    sq_conn: &Connection,
    pg_tx: &tokio_postgres::Transaction<'_>,
    spec: &TableSpec,
    batch_size: usize,
    truncate_first: bool,
) -> Result<TableMigrationReport, String> {
    let pg_rows_before = count_pg_rows_tx(pg_tx, spec.table).await?;
    // Check whether the table exists in the source SQLite DB.
    let exists: i64 = sq_conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [spec.table],
            |r| r.get(0),
        )
        .map_err(|e| format!("check sqlite table {}: {e}", spec.table))?;
    if exists == 0 {
        return Ok(TableMigrationReport {
            source_db: spec.source_db,
            table: spec.table,
            sqlite_rows: 0,
            postgres_rows_before: pg_rows_before,
            postgres_rows: pg_rows_before,
            copied_rows: 0,
        });
    }

    let sqlite_rows: i64 = sq_conn
        .query_row(&format!("SELECT COUNT(*) FROM {}", spec.table), [], |r| {
            r.get(0)
        })
        .map_err(|e| format!("count sqlite {}: {e}", spec.table))?;
    let sqlite_rows = sqlite_rows.max(0) as u64;

    // Intersect target column list with actual SQLite columns (handles older SQLite schemas cleanly).
    let mut pragma = sq_conn
        .prepare(&format!("PRAGMA table_info({})", spec.table))
        .map_err(|e| format!("table_info {}: {e}", spec.table))?;
    let present_cols: HashSet<String> = pragma
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| format!("read table_info {}: {e}", spec.table))?
        .filter_map(|r| r.ok())
        .collect();
    drop(pragma);

    let cols: Vec<&str> = spec
        .columns
        .iter()
        .copied()
        .filter(|c| present_cols.contains(*c))
        .collect();
    if cols.is_empty() {
        if sqlite_rows > 0 {
            return Err(format!(
                "SQLite table '{}' has {sqlite_rows} rows but 0 columns matching the expected migration schema",
                spec.table
            ));
        }
        return Ok(TableMigrationReport {
            source_db: spec.source_db,
            table: spec.table,
            sqlite_rows: 0,
            postgres_rows_before: pg_rows_before,
            postgres_rows: pg_rows_before,
            copied_rows: 0,
        });
    }

    if sqlite_rows == 0 {
        return Ok(TableMigrationReport {
            source_db: spec.source_db,
            table: spec.table,
            sqlite_rows: 0,
            postgres_rows_before: pg_rows_before,
            postgres_rows: pg_rows_before,
            copied_rows: 0,
        });
    }

    let col_list = cols.join(", ");
    let select_sql = format!(
        "SELECT rowid, {col_list} FROM {} WHERE rowid > ?1 ORDER BY rowid ASC LIMIT ?2",
        spec.table
    );

    let mut last_rowid: i64 = i64::MIN;
    let mut copied_rows = 0u64;

    loop {
        let batch: Vec<Vec<CellValue>> = {
            let mut stmt = sq_conn
                .prepare(&select_sql)
                .map_err(|e| format!("prepare sqlite select {}: {e}", spec.table))?;
            let mut rows_iter = stmt
                .query([last_rowid, batch_size as i64])
                .map_err(|e| format!("query sqlite {}: {e}", spec.table))?;
            let mut chunk = Vec::with_capacity(batch_size);
            while let Some(row) = rows_iter
                .next()
                .map_err(|e| format!("read sqlite row {}: {e}", spec.table))?
            {
                let rid: i64 = row
                    .get(0)
                    .map_err(|e| format!("decode {}.rowid: {e}", spec.table))?;
                last_rowid = rid;
                let mut vals = Vec::with_capacity(cols.len());
                for idx in 0..cols.len() {
                    let v: SqliteValue = row
                        .get(idx + 1)
                        .map_err(|e| format!("decode {}.col[{idx}]: {e}", spec.table))?;
                    vals.push(CellValue::from(v));
                }
                chunk.push(vals);
            }
            chunk
        };

        if batch.is_empty() {
            break;
        }
        let chunk_len = batch.len();
        copied_rows += flush_pg_batch_tx(
            pg_tx,
            spec.table,
            &col_list,
            cols.len(),
            &batch,
            !truncate_first,
        )
        .await?;
        if chunk_len < batch_size {
            break;
        }
    }

    let postgres_rows = count_pg_rows_tx(pg_tx, spec.table).await?;
    Ok(TableMigrationReport {
        source_db: spec.source_db,
        table: spec.table,
        sqlite_rows,
        postgres_rows_before: pg_rows_before,
        postgres_rows,
        copied_rows,
    })
}

fn approx_row_bytes(row: &[CellValue]) -> usize {
    row.iter()
        .map(|v| match v {
            CellValue::Text(s) => s.len() + 16,
            _ => 16,
        })
        .sum()
}

/// Insert a batch of SQLite rows into PostgreSQL using multi-row `INSERT ... VALUES (...), (...)`
/// chunks capped both by PostgreSQL's 65,535 bind-parameter limit and an 8 MiB payload budget so
/// 200k+ row tables migrate in seconds instead of hundreds of thousands of single-row round trips.
async fn flush_pg_batch_tx(
    tx: &tokio_postgres::Transaction<'_>,
    table: &str,
    col_list: &str,
    num_cols: usize,
    batch: &[Vec<CellValue>],
    allow_conflict_skip: bool,
) -> Result<u64, String> {
    if batch.is_empty() {
        return Ok(0);
    }
    const MAX_PARAMS_PER_STMT: usize = 30_000;
    const MAX_BYTES_PER_STMT: usize = 8 * 1024 * 1024;
    let max_rows_per_stmt = (MAX_PARAMS_PER_STMT / num_cols.max(1)).clamp(1, 500);

    let mut inserted = 0u64;
    let mut start = 0usize;
    while start < batch.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < batch.len() && (end - start) < max_rows_per_stmt {
            let row_bytes = approx_row_bytes(&batch[end]);
            if end > start && bytes + row_bytes > MAX_BYTES_PER_STMT {
                break;
            }
            bytes += row_bytes;
            end += 1;
        }
        let slice = &batch[start..end];
        let mut sql = format!("INSERT INTO {table} ({col_list}) VALUES ");
        let mut refs: Vec<&(dyn ToSql + Sync)> = Vec::with_capacity(slice.len() * num_cols);
        let mut param_idx = 1usize;
        for (r_idx, row_vals) in slice.iter().enumerate() {
            if r_idx > 0 {
                sql.push_str(", ");
            }
            sql.push('(');
            for (c_idx, val) in row_vals.iter().enumerate() {
                if c_idx > 0 {
                    sql.push_str(", ");
                }
                use std::fmt::Write as _;
                let _ = write!(sql, "${param_idx}");
                param_idx += 1;
                refs.push(val as &(dyn ToSql + Sync));
            }
            sql.push(')');
        }
        if allow_conflict_skip {
            sql.push_str(" ON CONFLICT DO NOTHING");
        }

        let n = tx
            .execute(sql.as_str(), &refs)
            .await
            .map_err(|e| format!("pg multi-row insert {table} ({} rows): {e}", slice.len()))?;
        inserted += n;
        start = end;
    }
    Ok(inserted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_covers_all_42_control_plane_tables_uniquely() {
        assert_eq!(ALL_TABLES.len(), 42);
        assert!(
            ALL_TABLES
                .iter()
                .any(|spec| spec.table == "usage_event_sources")
        );
        let names: HashSet<&str> = ALL_TABLES.iter().map(|t| t.table).collect();
        assert_eq!(
            names.len(),
            42,
            "all 42 table names must be globally unique"
        );
    }

    #[test]
    fn redacts_password_from_database_url() {
        assert_eq!(
            redact_database_url("postgres://anvil:supersecret@127.0.0.1:5432/anvil"),
            "postgres://anvil:****@127.0.0.1:5432/anvil"
        );
        assert_eq!(
            redact_database_url("postgres://anvil@127.0.0.1:5432/anvil"),
            "postgres://anvil@127.0.0.1:5432/anvil"
        );
    }
}

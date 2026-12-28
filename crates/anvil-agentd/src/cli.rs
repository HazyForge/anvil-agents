//! Clean-slate `anvil-agentd` CLI (daemon lifecycle + local/remote chat & cluster tooling).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anvil_protocol::{
    ClientSurface, DaemonEvent, DaemonWireFrame, EventCursor, FailoverPolicy, MeshProviderKind,
    OpsCallerPrincipal, OpsCodeExecRequest, OpsCodeLanguage, OpsCodeMode, OpsStreamKind,
    SubscriptionTopic,
};
use std::io::Write;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::client::DaemonClient;
use crate::config::{
    DEFAULT_HTTP_PORT, DaemonAuthMode, DaemonConfig, default_data_dir, default_socket_path,
};
use crate::server::DaemonServer;

pub async fn run_cli(args: Vec<String>) -> Result<(), String> {
    let mut iter = args.into_iter().skip(1);
    let Some(cmd) = iter.next() else {
        print_help();
        return Ok(());
    };
    let rest: Vec<String> = iter.collect();

    if !matches!(cmd.as_str(), "-h" | "--help" | "help") && has_help_flag(&rest) {
        print_subcommand_help(cmd.as_str(), rest.first().map(String::as_str));
        return Ok(());
    }

    match cmd.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            Ok(())
        }
        "-V" | "--version" | "version" => {
            println!("{}", crate::peer_update::format_version_banner());
            Ok(())
        }
        "internal-update-watchdog" => cmd_internal_update_watchdog(rest).await,
        "run" => cmd_run(rest).await,
        "start" => cmd_start(rest).await,
        "stop" => cmd_stop(rest).await,
        "status" => cmd_status(rest).await,
        "pause-all" => cmd_pause_all(rest, true).await,
        "resume-all" => cmd_resume_all(rest, true).await,
        "pause" => cmd_pause_all(rest, false).await,
        "resume" => cmd_resume_all(rest, false).await,
        "send" => cmd_send(rest).await,
        "chat" => cmd_chat(rest).await,
        "watch" => cmd_watch(rest).await,
        "projects" => cmd_projects(rest).await,
        "profile" | "profiles" => cmd_profile(rest).await,
        "contexts" => cmd_contexts(rest).await,
        "drive" => cmd_drive(rest).await,
        "schedule" | "schedules" => cmd_schedules(rest).await,
        "goal" | "goals" => cmd_goals(rest).await,
        "inbox" => cmd_inbox(rest).await,
        "sync" => cmd_sync(rest).await,
        "recover" => cmd_recover(rest).await,
        "ops" => cmd_ops(rest).await,
        "doctor" => cmd_doctor(rest).await,
        "quotas" | "quota" => cmd_quotas(rest).await,
        "resources" | "res" => cmd_resources(rest).await,
        "cluster" => cmd_cluster(rest).await,
        "update" | "updates" => cmd_update(rest).await,
        "pair" => cmd_pair(rest).await,
        "devices" => cmd_devices(rest).await,
        "push" => cmd_push(rest).await,
        "migrate-to-postgres" => cmd_migrate_to_postgres(rest).await,
        "systemd-unit" => cmd_systemd_unit(rest),
        other => Err(format!(
            "unknown subcommand '{other}'. Run `anvil-agentd --help` for usage."
        )),
    }
}

fn has_help_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "-h" || arg == "--help" {
            return true;
        }
    }
    false
}

fn print_subcommand_help(cmd: &str, sub: Option<&str>) {
    match (cmd, sub) {
        ("send", _) => println!(
            "Usage:\n  anvil-agentd send \"<message>\" [--node HOST] [--destination CHAT] [--wait] [conn-opts]"
        ),
        ("watch", _) => println!(
            "Usage:\n  anvil-agentd watch [--topics chat,projects,builder,cluster,viz] [--since-seq N] [conn-opts]"
        ),
        ("projects", _) => println!("Usage:\n  anvil-agentd projects [conn-opts]"),
        ("pause-all" | "pause", _) => println!(
            "Usage:\n  anvil-agentd pause-all [--reason TEXT] [--no-abort] [--json] [conn-opts]\n  anvil-agentd pause --all [--reason TEXT] [--no-abort] [--json] [conn-opts]\n  anvil-agentd pause --status [--json] [conn-opts]\n\nGlobally pause all autonomous builders, schedulers, Goal Director, Quota Strategist, and Agent Hall loops\nwhile preserving each project's prior pause state and returning active work items cleanly to `queued`."
        ),
        ("resume-all" | "resume", _) => println!(
            "Usage:\n  anvil-agentd resume-all [--json] [conn-opts]\n  anvil-agentd resume --all [--json] [conn-opts]\n\nLift daemon-wide global pause, restore each project's prior pause state, and wake unpaused queued work."
        ),
        ("doctor", _) => println!(
            "Usage:\n  anvil-agentd doctor [--json] [conn-opts]\n\nExits non-zero when one or more critical checks fail."
        ),
        ("profile" | "profiles", _) => println!(
            "Usage:\n  anvil-agentd profile <list|create|switch|delete|snapshot|snapshots|restore|delete-snapshot> [options] [conn-opts]\n  anvil-agentd profile create <NAME> [--description TEXT] [--tag TAG] [--seed blank|fixtures|clone|snapshot] [--from-profile ID] [--from-snapshot ID] [--switch]\n  anvil-agentd profile switch <PROFILE_ID>\n  anvil-agentd profile snapshot <NAME> [--description TEXT]"
        ),
        ("contexts", Some("add" | "upsert")) => println!(
            "Usage:\n  anvil-agentd contexts add --name \"Name\" --directive \"Prompt text\" [--id slug] [--description TEXT] [--kind law|guardrail|guidance] [--responsibility general|delivery_and_git|safety_and_uncertainty|architecture_and_code|verification_and_review|ops_and_cluster|harness_driving] [--scope global|projects|attached_only] [--project slug[,slug2]] [--targets auto,project_manager,builders,master_driver] [--target-models \"gpt-6.3-astra*,*astra*\"] [--priority 70] [--skill slug] [--disabled] [conn-opts]"
        ),
        ("contexts", Some("preview")) => println!(
            "Usage:\n  anvil-agentd contexts preview [--project slug] [--target|--role builders|master_driver|project_manager|specialists|system_ops] [--harness pi|codex|claude|agy|master] [--model slug] [conn-opts]"
        ),
        ("contexts", _) => println!(
            "Usage:\n  anvil-agentd contexts <list|templates|playbooks|add|delete|preview|skills> [options] [conn-opts]"
        ),
        ("drive", _) => println!(
            "Usage:\n  anvil-agentd drive <status|send|wait|read|answer|abort|diff> [options]\n\n  Spoken by a Master harness (via `anvil-drive`) over $ANVIL_DRIVER_SOCKET to drive its managed Subordinate harness.\n  Examples:\n    anvil-agentd drive status\n    anvil-agentd drive send \"Implement X and run cargo test\" --wait [--mode prompt|follow_up|steer] [--timeout 120]\n    anvil-agentd drive wait [--timeout 120]\n    anvil-agentd drive read [--tail 25]\n    anvil-agentd drive answer <request_id> --question <qid> --choice \"Option A\" [--wait] | --cancel\n    anvil-agentd drive diff\n    anvil-agentd drive abort"
        ),
        ("schedule" | "schedules", _) => println!(
            "Usage:\n  anvil-agentd schedules <list|add|pause|resume|fire|delete> [options] [conn-opts]\n  anvil-agentd schedules add --title \"...\" --prompt \"...\" (--every 24h | --after 10m) [--ops [--node HOST|all]] [--project '*'|<slug>] [--exclude a,b] [--agent <profile_id>] [--skip-if-unchanged true|false]"
        ),
        ("goal" | "goals", _) => println!(
            "Usage:\n  anvil-agentd goals <list|add|pause|resume|achieve|delete|sweep|veto|run-now|usage|shares|config> [options] [conn-opts]"
        ),
        ("sync", _) => println!(
            "Usage:\n  anvil-agentd sync <project-id> --to <node> [--from <node>] [--path <dir>] [--promote] [conn-opts]"
        ),
        ("recover", _) => println!(
            "Usage:\n  anvil-agentd recover <project-id> [--check] [--target <node>] [--force] [conn-opts]"
        ),
        ("ops", Some("run")) => println!(
            "Usage:\n  anvil-agentd ops run [--node HOST|all] [--lang python|bash|sh|node|ruby|powershell] (--code SRC | --file PATH) [--cwd DIR] [--timeout SECS] [conn-opts] [-- ARGS...]"
        ),
        ("ops", Some("watch")) => println!(
            "Usage:\n  anvil-agentd ops watch [<exec-id>] [conn-opts]"
        ),
        ("ops", Some("cancel")) => println!(
            "Usage:\n  anvil-agentd ops cancel <exec-id> [conn-opts]"
        ),
        ("ops", _) => println!(
            "Usage:\n  anvil-agentd ops <run|watch|cancel|policy> [options] [conn-opts]\n  anvil-agentd ops run [--node HOST|all] [--lang python|bash|sh|node|ruby|powershell] (--code SRC | --file PATH) [--cwd DIR] [--timeout SECS] [-- ARGS...]\n  anvil-agentd ops watch [<exec-id>]\n  anvil-agentd ops cancel <exec-id>\n  anvil-agentd ops policy"
        ),
        ("pair", _) => println!(
            "Usage:\n  anvil-agentd pair --label NAME [--surface mobile|desktop|tui|cli] [--ttl 300] [conn-opts]"
        ),
        ("devices", _) => println!(
            "Usage:\n  anvil-agentd devices [list | revoke <device-id>] [conn-opts]"
        ),
        ("update" | "updates", _) => println!(
            "Usage:\n  anvil-agentd update <status|rollout|rollback|policy|stage> [options] [conn-opts]\n  anvil-agentd update status [--json] [conn-opts]\n  anvil-agentd update rollout [--node HOST] [--force] [--allow-downgrade] [conn-opts]\n  anvil-agentd update rollback --node HOST [--force] [conn-opts]\n  anvil-agentd update policy [--auto on|off] [--drain-timeout SECS] [--verify-timeout SECS] [--cooldown SECS] [conn-opts]\n  anvil-agentd update stage <BINARY_PATH> --target <TRIPLE> [--data-dir PATH] [--version V] [--git-sha SHA]"
        ),
        ("migrate-to-postgres", _) => println!(
            "Usage:\n  anvil-agentd migrate-to-postgres [--data-dir PATH] [--database-url URL] [--truncate] [--batch-size N] [--allow-live]\n\nImports all 42 SQLite tables (messages.db, projects.db, daemon.db) into PostgreSQL in read-only mode,\nsynchronizes PostgreSQL sequences, verifies exact per-table row counts, and preserves the original SQLite files as backups."
        ),
        _ => print_help(),
    }
}

fn print_help() {
    println!(
        r#"anvil-agentd — Clean-slate background agent runtime daemon for Anvil Agents

USAGE:
  anvil-agentd <COMMAND> [OPTIONS]

DAEMON COMMANDS:
  run [options]             Run the daemon in the foreground (ideal for systemd/launchd)
  start [options]           Spawn anvil-agentd in the background and wait until ready
  stop [--data-dir PATH]    Gracefully stop the background daemon via its PID file
  status [conn-opts]        Show daemon health, active leader, mesh status, and head cursor
  pause-all [--reason TEXT] [--no-abort] [--json] [conn-opts]
                            Globally pause all heavy autonomous work (alias: `pause --all`; inspect: `pause --status`)
  resume-all [--json] [conn-opts]
                            Lift global pause and restore each project's exact prior pause state (alias: `resume --all`)
  doctor [--json] [conn-opts]
                            Diagnose cluster health and see remediation hints
  quotas [--refresh]        Show live remaining quota percentages across all AI subscriptions
  resources [--node NAME]   Show live CPU, load, RAM, disk, and active builders per cluster node
  systemd-unit [options]    Print a ready-to-install systemd --user unit file
  migrate-to-postgres [options]
                            Migrate existing SQLite DBs (42 tables) to PostgreSQL with row-count verification

MESSAGE & CLIENT COMMANDS:
  send "<msg>" [--node HOST] [--wait]
                            Send a message to the daemon (optionally targeting a host or waiting)
  chat [conn-opts]          Interactive terminal chat attached to the `chat` topic stream
  watch [--topics LIST]     Stream live events with optional `--since-seq N` cursor replay
  projects [conn-opts]      List tracked projects, stack counts, and workspace host/replica status
  profile <list|create|switch|delete|snapshot|snapshots|restore|delete-snapshot> [options]
                            Switch Anvil runtime profiles (`Main`, fixtures, debug) & revisit snapshots
  contexts <list|templates|playbooks|add|delete|preview|skills> [options]
                            Manage Composable Contexts & editable Model Driving Playbooks
  drive <status|send|wait|read|answer|abort|diff> [options]
                            Scoped Master -> Subordinate driver CLI (backed by $ANVIL_DRIVER_SOCKET)
  schedules <list|add|pause|resume|fire|delete> [options]
                            Manage Global Scheduler timers (single project or `*` all projects)
  goals <list|add|pause|resume|achieve|delete|sweep|veto|run-now|usage|shares|config> [options]
                            Manage cross-project Global Goals, daily quota usage & Goal Director autopilot
  sync <proj> --to <node>   Replicate a project's git repo + dirty edits Just-In-Time to another node
  recover <proj> [--check]  Inspect or safely promote an eligible replica when primary host is offline
  ops <run|watch|cancel|policy> [options]
                            Run & stream scripts across local/peer/all cluster nodes from one location
  cluster [conn-opts]       Inspect elected leader, peers, and NetBird/Tailscale mesh status
  update <status|rollout|rollback|policy|stage> [options]
                            Inspect & orchestrate drain-safe automatic peer binary updates
  --version                 Print compile-time version, Git SHA, target triple, and build epoch

AUTH & PAIRING COMMANDS:
  pair --label NAME [--surface mobile] [--ttl 300]
                            Mint a one-time pairing code for a mobile/TUI/desktop client
  devices [list | revoke <device-id>]
                            List or revoke paired remote devices
  push <status|configure-apns|devices|test> [options]
                            Configure direct Apple APNs (.p8) push notifications & inspect iOS push devices

COMMON CONNECTION OPTIONS:
  --socket PATH             Connect via Unix Domain Socket (default: $XDG_RUNTIME_DIR/anvil-agentd/daemon.sock)
  --remote URL              Connect to a remote daemon over HTTP/WS (e.g. http://100.78.10.2:4180)
  --token TOKEN             Bearer token for remote HTTP/WS auth (or ANVIL_AGENTD_TOKEN env)

COMMON DAEMON RUN/START OPTIONS:
  --data-dir PATH           Persistent state directory (messages.db, projects.db, daemon.db, kb/)
  --database-url URL        PostgreSQL URL (or ANVIL_DATABASE_URL) to back all control-plane stores instead of SQLite
  --http-bind ADDR          HTTP/WS bind address (default: 127.0.0.1:4180; `none` disables HTTP)
  --mesh-bind               Bind HTTP/WS directly to the discovered NetBird/Tailscale overlay IP
  --mesh PROVIDER           Mesh network adapter: auto | netbird | tailscale | static (default: auto)
  --mesh-group NAME         Optional NetBird group or Tailscale tag filter for auto-discovery
  --advertise URL           Explicit URL advertised to peer daemons and pairing hints
  --node-id ID              Explicit persistent NodeId override
  --node-label NAME         Human-readable host label (default: hostname)
  --peer URL                Repeatable peer daemon URL (can combine with NetBird/Tailscale discovery)
  --capability TAG          Repeatable extra capability tag advertised by this node (e.g. ios, gpu)
  --sandbox                 Run as an isolated Sandbox Node (non-voting observer, explicit-only placement,
                            never joins Raft quorum or steals leadership; or ANVIL_SANDBOX=1)
  --sandbox-root PATH       Host root directory confining workspaces, path syncs, and ops commands on
                            a Sandbox Node (implies --sandbox; default <data-dir>/sandbox-root)
  --worker-only             Run as a persistent non-voting Worker Node (full citizen for automatic
                            placement and `all` ops, no sandbox path jail, never votes/elects or
                            replicates control-plane SQLite DBs; or ANVIL_WORKER_ONLY=1)
  --failover POLICY         Leader failover policy: auto | availability | quorum (default: auto)
  --cluster-token SECRET    Shared cluster secret for /v1/peer/* RPCs (or ANVIL_CLUSTER_TOKEN)
  --admin-token SECRET      Operator bearer token for remote admin RPCs (or ANVIL_ADMIN_TOKEN)
  --auth-mode MODE          HTTP/WS auth posture: paired | local | strict (or ANVIL_AUTH_MODE)
  --checkpoint-secs N       Periodic builder checkpoint interval in seconds (default: 90, 0=off)
  --ops-code-mode MODE      Ops code execution mode: cluster | local_only | disabled (default: cluster)
  --ops-languages LIST      Comma-separated allowed ops script languages (default: all)
  --ops-max-timeout-secs N  Maximum ops script timeout in seconds (default: 180)
  --ops-require-cluster-token
                            Require ANVIL_CLUSTER_TOKEN before accepting remote /v1/peer/ops/ws runs
  --no-llm                  Disable live LLM provider probing (offline/test mode)"#
    );
}

pub(crate) fn parse_daemon_config(args: &[String]) -> Result<DaemonConfig, String> {
    let mut cfg = DaemonConfig::from_env();
    let mut explicit_socket = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                let v = args.get(i).ok_or("--data-dir requires a value")?;
                cfg.data_dir = Some(PathBuf::from(v));
                if !explicit_socket {
                    cfg.socket_path = Some(default_socket_path(cfg.data_dir.as_ref()));
                }
            }
            "--database-url" => {
                i += 1;
                let v = args.get(i).ok_or("--database-url requires a value")?;
                let trimmed = v.trim();
                cfg.database_url = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(trimmed.to_string())
                };
            }
            "--socket" => {
                i += 1;
                let v = args.get(i).ok_or("--socket requires a value")?;
                explicit_socket = true;
                if v == "none" {
                    cfg.socket_path = None;
                } else {
                    cfg.socket_path = Some(PathBuf::from(v));
                }
            }
            "--http-bind" => {
                i += 1;
                let v = args.get(i).ok_or("--http-bind requires a value")?;
                if v == "none" {
                    cfg.http_bind = None;
                } else {
                    cfg.http_bind = Some(
                        v.parse::<SocketAddr>()
                            .map_err(|e| format!("invalid --http-bind '{v}': {e}"))?,
                    );
                }
            }
            "--mesh-bind" => {
                cfg.bind_mesh_ip = true;
            }
            "--mesh" => {
                i += 1;
                let v = args.get(i).ok_or("--mesh requires a value")?;
                cfg.mesh_provider = MeshProviderKind::parse_loose(v)
                    .ok_or_else(|| format!("unknown --mesh provider '{v}' (use auto|netbird|tailscale|static)"))?;
            }
            "--mesh-group" | "--mesh-tag" => {
                i += 1;
                let v = args.get(i).ok_or("--mesh-group requires a value")?;
                cfg.mesh_tag_or_group = Some(v.clone());
            }
            "--advertise" => {
                i += 1;
                let v = args.get(i).ok_or("--advertise requires a value")?;
                cfg.advertise_addr = Some(v.clone());
            }
            "--node-id" => {
                i += 1;
                let v = args.get(i).ok_or("--node-id requires a value")?;
                cfg.node_id = Some(v.clone());
            }
            "--node-label" => {
                i += 1;
                let v = args.get(i).ok_or("--node-label requires a value")?;
                cfg.node_label = Some(v.clone());
            }
            "--peer" => {
                i += 1;
                let v = args.get(i).ok_or("--peer requires a value")?;
                cfg.peers.push(v.clone());
            }
            "--capability" | "--cap" => {
                i += 1;
                let v = args.get(i).ok_or("--capability requires a value")?;
                cfg.extra_capabilities.push(v.clone());
            }
            "--sandbox" => {
                cfg.sandbox = true;
            }
            "--sandbox-root" => {
                i += 1;
                let v = args.get(i).ok_or("--sandbox-root requires a value")?;
                cfg.sandbox = true;
                cfg.sandbox_root = Some(PathBuf::from(v));
            }
            "--worker-only" => {
                cfg.worker_only = true;
            }
            "--failover" => {
                i += 1;
                let v = args.get(i).ok_or("--failover requires a value")?;
                cfg.failover_policy = FailoverPolicy::parse_loose(v)
                    .ok_or_else(|| format!("unknown --failover '{v}' (use auto|availability|quorum)"))?;
            }
            "--cluster-token" => {
                i += 1;
                let v = args.get(i).ok_or("--cluster-token requires a value")?;
                cfg.cluster_token = Some(v.clone());
            }
            "--admin-token" => {
                i += 1;
                let v = args.get(i).ok_or("--admin-token requires a value")?;
                cfg.admin_token = Some(v.clone());
            }
            "--auth-mode" => {
                i += 1;
                let v = args.get(i).ok_or("--auth-mode requires a value")?;
                cfg.auth_mode = DaemonAuthMode::parse_loose(v).ok_or_else(|| {
                    format!("unknown --auth-mode '{v}' (use paired|local|strict)")
                })?;
                if matches!(cfg.auth_mode, DaemonAuthMode::Strict) {
                    cfg.allow_unauthenticated_loopback = false;
                }
            }
            "--checkpoint-secs" => {
                i += 1;
                let v = args.get(i).ok_or("--checkpoint-secs requires a value")?;
                cfg.checkpoint_interval_secs = v
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --checkpoint-secs '{v}': {e}"))?;
            }
            "--ops-code-mode" => {
                i += 1;
                let v = args.get(i).ok_or("--ops-code-mode requires a value")?;
                cfg.ops_code_policy.mode = OpsCodeMode::parse_loose(v).ok_or_else(|| {
                    format!("unknown --ops-code-mode '{v}' (use cluster|local_only|disabled)")
                })?;
            }
            "--ops-languages" => {
                i += 1;
                let v = args.get(i).ok_or("--ops-languages requires a value")?;
                let langs: Vec<OpsCodeLanguage> = v
                    .split(',')
                    .filter_map(OpsCodeLanguage::parse_loose)
                    .collect();
                if langs.is_empty() {
                    return Err(format!("no valid languages in --ops-languages '{v}'"));
                }
                cfg.ops_code_policy.allowed_languages = langs;
            }
            "--ops-max-timeout-secs" => {
                i += 1;
                let v = args.get(i).ok_or("--ops-max-timeout-secs requires a value")?;
                let secs = v
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --ops-max-timeout-secs '{v}': {e}"))?;
                if secs == 0 {
                    return Err("--ops-max-timeout-secs must be >= 1".to_string());
                }
                cfg.ops_code_policy.max_timeout_secs = secs;
            }
            "--ops-require-cluster-token" => {
                cfg.ops_code_policy.require_cluster_token_for_remote = true;
            }
            "--no-llm" => {
                cfg.enable_live_llm = false;
            }
            "--disable-auto-update" | "--disable-self-update" => {
                cfg.disable_self_update = true;
            }
            other => {
                return Err(format!("unrecognized daemon option '{other}'"));
            }
        }
        i += 1;
    }
    Ok(cfg)
}

fn build_client_from_args(args: &[String]) -> Result<(DaemonClient, Vec<String>), String> {
    let mut socket: Option<PathBuf> = None;
    let mut remote: Option<String> = None;
    let mut token: Option<String> = std::env::var("ANVIL_AGENTD_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut data_dir: Option<PathBuf> = None;
    let mut remaining = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" => {
                i += 1;
                socket = Some(PathBuf::from(
                    args.get(i).ok_or("--socket requires a value")?,
                ));
            }
            "--remote" => {
                i += 1;
                remote = Some(args.get(i).ok_or("--remote requires a value")?.clone());
            }
            "--token" => {
                i += 1;
                token = Some(args.get(i).ok_or("--token requires a value")?.clone());
            }
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--data-dir requires a value")?,
                ));
            }
            _ => remaining.push(args[i].clone()),
        }
        i += 1;
    }

    let client = if let Some(url) = remote {
        DaemonClient::remote(url, token)
    } else {
        let sock = socket.unwrap_or_else(|| {
            let dd = data_dir.unwrap_or_else(default_data_dir);
            default_socket_path(Some(&dd))
        });
        DaemonClient::unix(sock)
    };
    Ok((client, remaining))
}

async fn cmd_run(args: Vec<String>) -> Result<(), String> {
    let cfg = parse_daemon_config(&args)?;
    let data_dir_for_updates = cfg.data_dir.clone();
    // Run crash-loop rollback guard & read-only trampoline handoff BEFORE binding sockets or DBs.
    crate::peer_update::startup_update_guard(data_dir_for_updates.as_deref());

    let daemon = match DaemonServer::start(cfg).await {
        Ok(d) => d,
        Err(err) => {
            crate::peer_update::rollback_on_startup_error(data_dir_for_updates.as_deref(), &err);
            return Err(err);
        }
    };
    let health = daemon.runtime.health().await;

    println!(
        "anvil-agentd running [node={} label={} role={} term={}]",
        health.node.node_id,
        health.node.label,
        health.role.as_str(),
        health.role.term()
    );
    if let Some(ref b) = health.build {
        println!("  build: {} [{}]", b.short_label(), b.target_triple);
    }
    println!("  db:   {}", daemon.runtime.storage_backend_name());
    if let Some(ref sock) = daemon.socket_path {
        println!("  uds:  {}", sock.display());
    }
    if let Some(addr) = daemon.http_addr {
        println!("  http: http://{addr}  (ws://{addr}/v1/ws)");
        println!("  chat: http://{addr}/mobile");
    }
    println!(
        "  mesh: {} (online={} ip={})",
        health.mesh_provider,
        health.mesh_online,
        health.mesh_ip.as_deref().unwrap_or("-")
    );
    println!(
        "  llm:  {} / {} (configured={})",
        health.llm_provider, health.llm_model, health.llm_configured
    );

    let updater_for_restart = daemon.mesh.updater().clone();
    let restart_action = tokio::select! {
        _ = wait_for_shutdown_signal() => None,
        action = updater_for_restart.wait_for_restart_request() => Some(action),
    };
    if restart_action.is_some() {
        println!("anvil-agentd shutting down gracefully for self-update restart...");
    } else {
        println!("anvil-agentd shutting down gracefully...");
    }
    daemon.shutdown().await;
    if let Some(action) = restart_action {
        crate::peer_update::spawn_watchdog_and_reexec(&action, data_dir_for_updates.as_deref())?;
    }
    Ok(())
}

async fn cmd_start(args: Vec<String>) -> Result<(), String> {
    let cfg = parse_daemon_config(&args)?;
    let exe = std::env::current_exe().map_err(|e| format!("resolve current exe: {e}"))?;
    let data_dir = cfg.data_dir.clone().unwrap_or_else(default_data_dir);
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("create data dir: {e}"))?;
    let log_path = data_dir.join("anvil-agentd.log");
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("open log {}: {e}", log_path.display()))?;
    let log_err = log_file
        .try_clone()
        .map_err(|e| format!("clone log file: {e}"))?;

    let mut child_args = vec!["run".to_string()];
    child_args.extend(args);

    let mut cmd = std::process::Command::new(exe);
    cmd.args(&child_args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("spawn background daemon: {e}"))?;

    let probe_client = if let Some(ref sock) = cfg.socket_path {
        DaemonClient::unix(sock)
    } else if let Some(addr) = cfg.http_bind {
        DaemonClient::remote(format!("http://{addr}"), cfg.admin_token.clone())
    } else {
        return Err("neither UDS nor HTTP is enabled".to_string());
    };

    for _ in 0..40 {
        if let Ok(h) = probe_client.health().await {
            println!(
                "anvil-agentd started in background (pid={} node={} role={} log={})",
                child.id(),
                h.node.node_id,
                h.role.as_str(),
                log_path.display()
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(125)).await;
    }

    Err(format!(
        "daemon spawned (pid={}) but did not respond within 5s — check {}",
        child.id(),
        log_path.display()
    ))
}

async fn cmd_stop(args: Vec<String>) -> Result<(), String> {
    let mut data_dir = default_data_dir();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--data-dir" {
            i += 1;
            data_dir = PathBuf::from(args.get(i).ok_or("--data-dir requires a value")?);
        }
        i += 1;
    }
    let pid_path = data_dir.join("anvil-agentd.pid");
    let raw = std::fs::read_to_string(&pid_path)
        .map_err(|_| format!("no PID file found at {} — is anvil-agentd running?", pid_path.display()))?;
    let pid: i32 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid PID in {}", pid_path.display()))?;
    if pid <= 1 {
        return Err(format!(
            "refusing to signal unsafe PID {pid} from {}",
            pid_path.display()
        ));
    }

    let status = std::process::Command::new("kill")
        .args(["-TERM", "--", &pid.to_string()])
        .status()
        .map_err(|e| format!("send SIGTERM to {pid}: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&pid_path);
        return Err(format!("process {pid} is not running (removed stale PID file)"));
    }

    for _ in 0..30 {
        if !pid_path.exists() {
            println!("anvil-agentd (pid={pid}) stopped.");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("sent SIGTERM to anvil-agentd (pid={pid}).");
    Ok(())
}

async fn cmd_status(args: Vec<String>) -> Result<(), String> {
    let (client, _) = build_client_from_args(&args)?;
    let h = client.health().await?;
    println!("service:  {} (protocol v{})", h.service, h.protocol_version);
    if let Some(ref b) = h.build {
        println!("build:    {} [{}]", b.short_label(), b.target_triple);
    }
    println!("node:     {} ({})", h.node.node_id, h.node.label);
    println!("role:     {} (term={})", h.role.as_str(), h.role.term());
    println!("cursor:   {}", h.head_cursor);
    println!(
        "mesh:     {} (online={} ip={})",
        h.mesh_provider,
        h.mesh_online,
        h.mesh_ip.as_deref().unwrap_or("-")
    );
    println!(
        "llm:      {} / {} (configured={})",
        h.llm_provider, h.llm_model, h.llm_configured
    );
    if h.global_paused {
        let gp = h.global_pause.as_ref();
        let since = gp
            .and_then(|s| s.paused_at)
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "-".to_string());
        let reason = gp
            .and_then(|s| s.reason.as_deref())
            .unwrap_or("-");
        let snap_count = gp.map(|s| s.prior_project_paused.len()).unwrap_or(0);
        println!(
            "paused:   GLOBAL PAUSE ACTIVE (since={since}, reason={reason}, saved_projects={snap_count})"
        );
    } else {
        println!("paused:   no");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PauseCliArgs {
    status_only: bool,
    reason: Option<String>,
    abort_active: bool,
    json: bool,
}

fn parse_pause_cli_args(rest: &[String], implied_all: bool) -> Result<PauseCliArgs, String> {
    let mut all = implied_all;
    let mut status_only = false;
    let mut reason: Option<String> = None;
    let mut abort_active = true;
    let mut json = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--all" | "-a" => all = true,
            "--status" => status_only = true,
            "--no-abort" => abort_active = false,
            "--json" => json = true,
            "--reason" | "-r" => {
                i += 1;
                let v = rest.get(i).ok_or("--reason requires a value")?;
                reason = Some(v.clone());
            }
            "status" if !implied_all => status_only = true,
            other => {
                return Err(format!(
                    "unrecognized pause option '{other}'. Run `anvil-agentd pause-all --help`."
                ));
            }
        }
        i += 1;
    }
    if !status_only && !all {
        return Err(
            "specify `--all` (or use `anvil-agentd pause-all`) to pause globally, or `--status` to inspect global pause state"
                .to_string(),
        );
    }
    Ok(PauseCliArgs {
        status_only,
        reason,
        abort_active,
        json,
    })
}

fn parse_resume_cli_args(rest: &[String], implied_all: bool) -> Result<bool, String> {
    let mut all = implied_all;
    let mut json = false;
    for arg in rest {
        match arg.as_str() {
            "--all" | "-a" => all = true,
            "--json" => json = true,
            other => {
                return Err(format!(
                    "unrecognized resume option '{other}'. Run `anvil-agentd resume-all --help`."
                ));
            }
        }
    }
    if !all {
        return Err(
            "specify `--all` (or use `anvil-agentd resume-all`) to lift global pause".to_string(),
        );
    }
    Ok(json)
}

async fn cmd_pause_all(args: Vec<String>, implied_all: bool) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let parsed = parse_pause_cli_args(&rest, implied_all)?;
    if parsed.status_only {
        let st = client.get_global_pause().await?;
        if parsed.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".to_string())
            );
            return Ok(());
        }
        if st.global_paused {
            println!(
                "global_paused: true (since={} reason={} saved_projects={})",
                st.paused_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "-".to_string()),
                st.reason.as_deref().unwrap_or("-"),
                st.prior_project_paused.len()
            );
            for (pid, was_paused) in &st.prior_project_paused {
                println!(
                    "  - {pid}: prior_paused={}",
                    if *was_paused { "true" } else { "false" }
                );
            }
        } else {
            println!("global_paused: false");
        }
        return Ok(());
    }

    let res = client
        .pause_all(parsed.reason, parsed.abort_active)
        .await?;
    if parsed.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }
    if res.changed {
        println!(
            "Global Pause All activated (projects_paused={}, builders_aborted={}/{}, leases_released={}, leases_fenced={}, work_items_requeued={}, tasks_aborted={})",
            res.projects_affected,
            res.active_builders_abort_confirmed,
            res.active_builders_abort_attempted,
            res.leases_released,
            res.leases_fenced,
            res.work_items_requeued,
            res.agent_hall_tasks_aborted
        );
    } else {
        println!(
            "Global Pause All already active (saved_projects={}, builders_aborted={}/{}, leases_released={}, leases_fenced={}, work_items_requeued={}, tasks_aborted={})",
            res.state.prior_project_paused.len(),
            res.active_builders_abort_confirmed,
            res.active_builders_abort_attempted,
            res.leases_released,
            res.leases_fenced,
            res.work_items_requeued,
            res.agent_hall_tasks_aborted
        );
    }
    for err in &res.termination_errors {
        println!("  termination_error: {err}");
    }
    if let Some(ref reason) = res.state.reason {
        println!("  reason: {reason}");
    }
    Ok(())
}

async fn cmd_resume_all(args: Vec<String>, implied_all: bool) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let json = parse_resume_cli_args(&rest, implied_all)?;
    let res = client.resume_all().await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }
    if res.changed {
        println!(
            "Global Resume All complete (restored_active={}, kept_paused={}, projects_woken={})",
            res.projects_resumed, res.projects_kept_paused, res.projects_woken
        );
    } else {
        println!("Daemon is not globally paused.");
    }
    Ok(())
}

async fn cmd_send(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut wait = false;
    let mut destination: Option<String> = None;
    let mut target_worker: Option<String> = None;
    let mut parts = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--wait" => wait = true,
            "--destination" => {
                i += 1;
                destination = Some(rest.get(i).ok_or("--destination requires a value")?.clone());
            }
            "--node" | "--target-worker" => {
                i += 1;
                target_worker = Some(rest.get(i).ok_or("--node requires a value")?.clone());
            }
            _ => parts.push(rest[i].clone()),
        }
        i += 1;
    }
    let content = parts.join(" ");
    if content.trim().is_empty() {
        return Err(
            "usage: anvil-agentd send \"<message>\" [--node HOST] [--destination CHAT] [--wait]"
                .to_string(),
        );
    }

    let mut sub = if wait {
        let head = client.health().await?.head_cursor;
        Some(
            client
                .subscribe(
                    vec![SubscriptionTopic::Chat, SubscriptionTopic::Cluster],
                    Some(head),
                    destination.clone(),
                    ClientSurface::Cli,
                )
                .await?,
        )
    } else {
        None
    };

    let (msg_id, hist_seq, cursor, dedup) = client
        .send_message_targeted(content, destination, ClientSurface::Cli, None, target_worker)
        .await?;
    println!(
        "sent [id={msg_id} history_seq={hist_seq} cursor={cursor} dedup={dedup}]"
    );

    if let Some(ref mut stream) = sub {
        println!("waiting for outbound reply (up to 60s)...");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, stream.recv()).await {
                Ok(Some(DaemonWireFrame::Event { envelope })) => {
                    match envelope.event {
                        DaemonEvent::OpsCodeStarted {
                            target_node_label,
                            language,
                            code_preview,
                            ..
                        } => {
                            println!("\n[ops:{target_node_label} {language}] $ {code_preview}");
                        }
                        DaemonEvent::OpsCodeChunk {
                            target_node_label,
                            stream: kind,
                            data,
                            ..
                        } => {
                            for line in data.split_inclusive('\n') {
                                match kind {
                                    OpsStreamKind::Stdout => {
                                        print!("[ops:{target_node_label}] {line}");
                                        let _ = std::io::stdout().flush();
                                    }
                                    OpsStreamKind::Stderr => {
                                        eprint!("[ops:{target_node_label} stderr] {line}");
                                        let _ = std::io::stderr().flush();
                                    }
                                }
                            }
                        }
                        DaemonEvent::OpsCodeFinished {
                            target_node_label,
                            ok,
                            exit_code,
                            duration_ms,
                            ..
                        } => {
                            println!(
                                "[ops:{target_node_label}] done ok={ok} exit={exit_code} ({duration_ms}ms)"
                            );
                        }
                        DaemonEvent::OutboundDelivered {
                            content,
                            widgets,
                            requires_reply,
                            ..
                        } => {
                            println!("\n[assistant] {content}");
                            for w in widgets {
                                match w {
                                    anvil_protocol::ChatWidgetDto::QueueReceipt(r) => {
                                        println!("  [receipt: {} | {}] {} — {}", r.project_id, r.status, r.goal, r.understood);
                                        if r.items.len() >= 2 {
                                            for it in &r.items {
                                                println!("     • {} [{}]", it.title, it.status);
                                            }
                                        }
                                    }
                                    anvil_protocol::ChatWidgetDto::GoalDispatchNotice(n) => {
                                        println!(
                                            "  [goal-director {} | {}] {} -> {} ({}/{})",
                                            n.dispatch_id,
                                            n.status.as_str(),
                                            n.title,
                                            n.project_id,
                                            n.provider,
                                            n.required_harness
                                        );
                                    }
                                    anvil_protocol::ChatWidgetDto::QuestionPrompt(qp) => {
                                        println!(
                                            "  [question {} | {}] {}",
                                            qp.prompt_id,
                                            qp.status.as_str(),
                                            qp.title
                                        );
                                        for q in &qp.questions {
                                            let opts: Vec<&str> = q
                                                .options
                                                .iter()
                                                .map(|o| o.label.as_str())
                                                .collect();
                                            println!(
                                                "     ? {} [{}]",
                                                q.question,
                                                opts.join(" | ")
                                            );
                                        }
                                    }
                                    anvil_protocol::ChatWidgetDto::ArtifactGallery(g) => {
                                        println!(
                                            "  [artifacts: {} | {} item(s)] {}",
                                            g.project_id,
                                            g.artifacts.len(),
                                            g.title
                                        );
                                        for a in &g.artifacts {
                                            println!(
                                                "     • {} [{} · {}] -> {}",
                                                a.title, a.artifact_kind, a.retention, a.url
                                            );
                                        }
                                    }
                                }
                            }
                            if requires_reply {
                                println!("  [awaiting your reply]");
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                Ok(Some(_)) => continue,
                _ => {
                    println!("timed out waiting for reply.");
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn cmd_chat(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut destination: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--destination" {
            i += 1;
            destination = Some(rest.get(i).ok_or("--destination requires a value")?.clone());
        }
        i += 1;
    }

    // Print recent durable chat timeline first so you catch up immediately.
    let page = client
        .chat_timeline(destination.clone(), None, None, 20)
        .await?;
    println!("--- Anvil Agents (destination={}) ---", page.destination);
    for entry in &page.entries {
        println!("[{}] {}", entry.sender, entry.content);
        for w in &entry.widgets {
            match w {
                anvil_protocol::ChatWidgetDto::QueueReceipt(r) => {
                    println!("   └─ [{} · {}] {}", r.project_id, r.status, r.goal);
                    if r.items.len() >= 2 {
                        for it in &r.items {
                            println!("       • {} [{}]", it.title, it.status);
                        }
                    }
                }
                anvil_protocol::ChatWidgetDto::GoalDispatchNotice(n) => {
                    println!(
                        "   └─ [Goal Director {} · {}] {} -> {} ({})",
                        n.dispatch_id,
                        n.status.as_str(),
                        n.title,
                        n.project_id,
                        n.required_harness
                    );
                }
                anvil_protocol::ChatWidgetDto::QuestionPrompt(qp) => {
                    println!(
                        "   └─ [Question {} · {}] {}",
                        qp.prompt_id,
                        qp.status.as_str(),
                        qp.title
                    );
                    for q in &qp.questions {
                        let opts: Vec<&str> =
                            q.options.iter().map(|o| o.label.as_str()).collect();
                        println!("       ? {} [{}]", q.question, opts.join(" | "));
                    }
                }
                anvil_protocol::ChatWidgetDto::ArtifactGallery(g) => {
                    println!(
                        "   └─ [Artifacts: {} · {} item(s)] {}",
                        g.project_id,
                        g.artifacts.len(),
                        g.title
                    );
                    for a in &g.artifacts {
                        println!(
                            "       • {} [{} · {}] -> {}",
                            a.title, a.artifact_kind, a.retention, a.url
                        );
                    }
                }
            }
        }
    }
    println!("Type a message and press Enter (/node <host|auto> to target a node, /quit to exit).\n");

    let mut target_worker: Option<String> = None;
    let mut stream = client
        .subscribe(
            vec![SubscriptionTopic::Chat, SubscriptionTopic::Cluster],
            Some(page.head_cursor),
            destination.clone(),
            ClientSurface::Tui,
        )
        .await?;

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            maybe_line = stdin_lines.next_line() => {
                match maybe_line {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed == "/quit" || trimmed == "/exit" {
                            break;
                        }
                        if let Some(arg) = trimmed.strip_prefix("/node") {
                            let val = arg.trim();
                            if val.is_empty() || val.eq_ignore_ascii_case("auto") {
                                target_worker = None;
                                println!("Target node: Auto (capability-aware placement)");
                            } else {
                                target_worker = Some(val.to_string());
                                println!("Target node pinned to: {val}");
                            }
                            continue;
                        }
                        if let Err(err) = client
                            .send_message_targeted(
                                trimmed,
                                destination.clone(),
                                ClientSurface::Tui,
                                None,
                                target_worker.clone(),
                            )
                            .await
                        {
                            eprintln!("send error: {err}");
                        }
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            maybe_frame = stream.recv() => {
                match maybe_frame {
                    Some(DaemonWireFrame::Event { envelope }) => {
                        match envelope.event {
                            DaemonEvent::OpsCodeStarted {
                                target_node_label,
                                language,
                                code_preview,
                                ..
                            } => {
                                println!("\n[ops:{target_node_label} {language}] $ {code_preview}");
                            }
                            DaemonEvent::OpsCodeChunk {
                                target_node_label,
                                stream: kind,
                                data,
                                ..
                            } => {
                                for line in data.split_inclusive('\n') {
                                    match kind {
                                        OpsStreamKind::Stdout => {
                                            print!("[ops:{target_node_label}] {line}");
                                            let _ = std::io::stdout().flush();
                                        }
                                        OpsStreamKind::Stderr => {
                                            eprint!("[ops:{target_node_label} stderr] {line}");
                                            let _ = std::io::stderr().flush();
                                        }
                                    }
                                }
                            }
                            DaemonEvent::OpsCodeFinished {
                                target_node_label,
                                ok,
                                exit_code,
                                duration_ms,
                                ..
                            } => {
                                println!(
                                    "[ops:{target_node_label}] done ok={ok} exit={exit_code} ({duration_ms}ms)"
                                );
                            }
                            DaemonEvent::OutboundDelivered { content, widgets, requires_reply, .. } => {
                                println!("\n[assistant] {content}");
                                for w in widgets {
                                    match w {
                                        anvil_protocol::ChatWidgetDto::QueueReceipt(r) => {
                                            println!("   └─ [{} · {}] {}", r.project_id, r.status, r.goal);
                                            if r.items.len() >= 2 {
                                                for it in &r.items {
                                                    println!("       • {} [{}]", it.title, it.status);
                                                }
                                            }
                                        }
                                        anvil_protocol::ChatWidgetDto::GoalDispatchNotice(n) => {
                                            println!(
                                                "   └─ [Goal Director {} · {}] {} -> {} ({}) — run `anvil-agentd goals veto {}` to stop",
                                                n.dispatch_id,
                                                n.status.as_str(),
                                                n.title,
                                                n.project_id,
                                                n.required_harness,
                                                n.dispatch_id
                                            );
                                        }
                                        anvil_protocol::ChatWidgetDto::QuestionPrompt(qp) => {
                                            println!(
                                                "   └─ [Question {} · {}] {}",
                                                qp.prompt_id,
                                                qp.status.as_str(),
                                                qp.title
                                            );
                                            for q in &qp.questions {
                                                let opts: Vec<&str> = q
                                                    .options
                                                    .iter()
                                                    .map(|o| o.label.as_str())
                                                    .collect();
                                                println!(
                                                    "       ? {} [{}]",
                                                    q.question,
                                                    opts.join(" | ")
                                                );
                                            }
                                        }
                                        anvil_protocol::ChatWidgetDto::ArtifactGallery(g) => {
                                            println!(
                                                "   └─ [Artifacts: {} · {} item(s)] {}",
                                                g.project_id,
                                                g.artifacts.len(),
                                                g.title
                                            );
                                            for a in &g.artifacts {
                                                println!(
                                                    "       • {} [{} · {}] -> {}",
                                                    a.title, a.artifact_kind, a.retention, a.url
                                                );
                                            }
                                        }
                                    }
                                }
                                if requires_reply {
                                    println!("   └─ [reply requested]");
                                }
                            }
                            _ => {}
                        }
                    }
                    None => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn cmd_watch(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut topics = SubscriptionTopic::tui_default();
    let mut since: Option<EventCursor> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--topics" => {
                i += 1;
                let raw = rest.get(i).ok_or("--topics requires a value")?;
                topics = raw
                    .split(',')
                    .filter_map(SubscriptionTopic::parse_loose)
                    .collect();
            }
            "--since-seq" => {
                i += 1;
                let raw = rest.get(i).ok_or("--since-seq requires a value")?;
                let seq = raw
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --since-seq: {e}"))?;
                since = Some(EventCursor::new(0, seq));
            }
            _ => {}
        }
        i += 1;
    }

    let mut stream = client
        .subscribe(topics, since, None, ClientSurface::Cli)
        .await?;
    while let Some(frame) = stream.recv().await {
        println!(
            "{}",
            serde_json::to_string(&frame).unwrap_or_else(|_| "{}".to_string())
        );
    }
    Ok(())
}

async fn cmd_projects(args: Vec<String>) -> Result<(), String> {
    let (client, _) = build_client_from_args(&args)?;
    let projects = client.list_projects().await?;
    if projects.is_empty() {
        println!("No tracked projects.");
        return Ok(());
    }
    for p in projects {
        let host = match p.host_status {
            anvil_protocol::WorkspaceHostStatus::Unbound => "unbound".to_string(),
            anvil_protocol::WorkspaceHostStatus::Online { host_id } => format!("online@{host_id}"),
            anvil_protocol::WorkspaceHostStatus::HostOffline { host_id, .. } => {
                format!("HOST_OFFLINE@{host_id}")
            }
        };
        let replicas_tag = if p.replicas.is_empty() {
            String::new()
        } else {
            let names: Vec<String> = p
                .replicas
                .iter()
                .map(|r| {
                    let lbl = if r.label.is_empty() {
                        r.worker_id.as_str()
                    } else {
                        r.label.as_str()
                    };
                    if r.has_dirty_snapshot {
                        format!("{lbl}*")
                    } else {
                        lbl.to_string()
                    }
                })
                .collect();
            format!("  replicas=[{}]", names.join(","))
        };
        let active_tag = if p.active_work_title.is_some() {
            "yes"
        } else {
            "no "
        };
        println!(
            "{:<20} {:<18} active={} queued={:<3} harness={:<8} paused={}  {}{}",
            p.project_id,
            host,
            active_tag,
            p.queued_count,
            p.preferred_harness,
            p.builder_paused,
            p.workspace_path.as_deref().unwrap_or("-"),
            replicas_tag
        );
        if let Some(ref active_title) = p.active_work_title {
            println!("    active: {active_title}");
        }
        if let Some(ref rec) = p.recovery_assessment {
            println!("    recovery: {}", rec.summary);
        }
    }
    Ok(())
}

async fn cmd_recover(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut project_id: Option<String> = None;
    let mut target_worker: Option<String> = None;
    let mut check_only = false;
    let mut force = false;
    let mut i = 0usize;
    while i < rest.len() {
        match rest[i].as_str() {
            "--check" | "--dry-run" => check_only = true,
            "--force" => force = true,
            "--target" | "--node" | "--to" => {
                i += 1;
                target_worker = rest.get(i).cloned();
            }
            other if !other.starts_with('-') && project_id.is_none() => {
                project_id = Some(other.to_string());
            }
            other => {
                return Err(format!(
                    "unknown recover flag '{other}'. Usage: anvil-agentd recover <project-id> [--check] [--target <node>] [--force]"
                ));
            }
        }
        i += 1;
    }
    let pid = project_id.ok_or(
        "usage: anvil-agentd recover <project-id> [--check] [--target <node>] [--force]",
    )?;
    if check_only {
        let assessment = client.inspect_replica_recovery(&pid).await?;
        println!("Project:     {}", assessment.project_id);
        println!("Primary:     {} (offline={})", assessment.primary_worker_id.as_deref().unwrap_or("none"), assessment.primary_offline);
        println!("Recoverable: {}", assessment.recoverable);
        println!("Summary:     {}", assessment.summary);
        for c in &assessment.candidates {
            println!(
                "  - {} ({}) path={} gen={}/{} eligible={} online={}",
                c.worker_label,
                c.worker_id,
                c.path,
                c.sync_generation,
                c.primary_sync_generation,
                c.eligible,
                c.online
            );
            if !c.required_toolchains.is_empty() {
                println!("      required toolchains: {}", c.required_toolchains.join(", "));
            }
            if !c.blockers.is_empty() {
                println!("      blockers: {}", c.blockers.join("; "));
            }
        }
        return Ok(());
    }
    let res = client
        .promote_replica_for_recovery(&pid, target_worker, force)
        .await?;
    println!(
        "Promoted replica '{}' (gen #{}) at {} to primary for project '{}'",
        res["promoted_worker_label"].as_str().unwrap_or("?"),
        res["sync_generation"].as_u64().unwrap_or(0),
        res["promoted_path"].as_str().unwrap_or("?"),
        pid
    );
    Ok(())
}

async fn cmd_sync(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut project_id: Option<String> = None;
    let mut target_worker: Option<String> = None;
    let mut source_worker: Option<String> = None;
    let mut target_path: Option<String> = None;
    let mut promote_primary = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--to" | "--target" | "--node" => {
                i += 1;
                target_worker = rest.get(i).cloned();
            }
            "--from" | "--source" => {
                i += 1;
                source_worker = rest.get(i).cloned();
            }
            "--path" => {
                i += 1;
                target_path = rest.get(i).cloned();
            }
            "--promote" => {
                promote_primary = true;
            }
            other if !other.starts_with('-') && project_id.is_none() => {
                project_id = Some(other.to_string());
            }
            other => {
                return Err(format!(
                    "unknown sync flag '{other}'. Usage: anvil-agentd sync <project-id> --to <node> [--from <node>] [--path <dir>] [--promote]"
                ));
            }
        }
        i += 1;
    }

    let pid = project_id
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "usage: anvil-agentd sync <project-id> --to <node> [--promote]".to_string())?;
    let to = target_worker
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "missing required `--to <node>` target host label or node_id".to_string())?;

    let report = client
        .sync_project_workspace(&pid, &to, source_worker, target_path, promote_primary)
        .await?;
    let bytes = report["bytes_transferred"].as_u64().unwrap_or(0);
    let target_label = report["target_label"]
        .as_str()
        .or_else(|| report["target_worker"].as_str())
        .unwrap_or(&to);
    let resolved_path = report["target_path"].as_str().unwrap_or("-");
    let dirty = report["has_dirty_snapshot"].as_bool().unwrap_or(false);
    let skipped = report["skipped_up_to_date"].as_bool().unwrap_or(false);
    let inc = report["incremental"].as_bool().unwrap_or(false);
    println!(
        "synced `{pid}` -> `{target_label}` ({resolved_path}) | {} | dirty={} | promoted={}",
        if skipped {
            "already up-to-date (0 B)".to_string()
        } else if inc {
            format!("{bytes} B delta bundle")
        } else {
            format!("{bytes} B bundle")
        },
        dirty,
        promote_primary
    );
    Ok(())
}

async fn cmd_ops(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let Some(sub) = rest.first().map(String::as_str) else {
        println!(
            "Usage:\n  anvil-agentd ops run [--node HOST|all] [--lang python|bash|sh|node|ruby|powershell] (--code SRC | --file PATH) [--cwd DIR] [--timeout SECS] [-- ARGS...]\n  anvil-agentd ops watch\n  anvil-agentd ops cancel <exec-id>\n  anvil-agentd ops policy"
        );
        return Ok(());
    };
    let tail = &rest[1..];
    match sub {
        "policy" => {
            let p = client.ops_policy().await?;
            let allowed: Vec<&str> = p.allowed_languages.iter().map(|l| l.as_str()).collect();
            let avail: Vec<&str> = p
                .available_interpreters
                .iter()
                .map(|l| l.as_str())
                .collect();
            println!("mode:                     {}", p.mode);
            println!(
                "require_cluster_token:    {}",
                p.require_cluster_token_for_remote
            );
            println!(
                "timeout_secs:             default={}s  max={}s",
                p.default_timeout_secs, p.max_timeout_secs
            );
            println!("max_output_bytes:         {}", p.max_output_bytes);
            println!("max_concurrent:           {}", p.max_concurrent);
            println!("allowed_languages:        [{}]", allowed.join(", "));
            println!("available_interpreters:   [{}]", avail.join(", "));
            println!(
                "custom_authorizer:        {}",
                if p.custom_authorizer_attached {
                    "attached"
                } else {
                    "none (local policy only)"
                }
            );
            Ok(())
        }
        "cancel" => {
            let id = tail
                .first()
                .ok_or("usage: anvil-agentd ops cancel <exec-id>")?;
            let msg = client.cancel_ops_code(id).await?;
            println!("{msg}");
            Ok(())
        }
        "watch" => {
            let filter_exec_id: Option<String> = tail
                .first()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.starts_with('-'));
            let head = client.health().await?.head_cursor;
            let mut stream = client
                .subscribe(
                    vec![SubscriptionTopic::Cluster],
                    Some(head),
                    None,
                    ClientSurface::Cli,
                )
                .await?;
            if let Some(ref fid) = filter_exec_id {
                println!("Watching ops execution {fid} (exits when finished; Ctrl-C to stop)...");
            } else {
                println!("Watching live cluster ops streams (Ctrl-C to exit)...");
            }
            let mut started_nodes: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut finished_nodes: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            while let Some(frame) = stream.recv().await {
                if let DaemonWireFrame::Event { envelope } = frame {
                    match envelope.event {
                        DaemonEvent::OpsCodeStarted {
                            exec_id,
                            target_node_label,
                            language,
                            caller,
                            code_preview,
                            ..
                        } => {
                            if filter_exec_id.as_deref().is_some_and(|f| f != exec_id) {
                                continue;
                            }
                            started_nodes.insert(target_node_label.clone());
                            println!(
                                "==> [{target_node_label}] start {exec_id} ({language}, caller={caller}): {code_preview}"
                            );
                        }
                        DaemonEvent::OpsCodeChunk {
                            exec_id,
                            target_node_label,
                            stream: kind,
                            data,
                            ..
                        } => {
                            if filter_exec_id.as_deref().is_some_and(|f| f != exec_id) {
                                continue;
                            }
                            for line in data.split_inclusive('\n') {
                                match kind {
                                    OpsStreamKind::Stdout => {
                                        print!("[{target_node_label}] {line}");
                                        let _ = std::io::stdout().flush();
                                    }
                                    OpsStreamKind::Stderr => {
                                        eprint!("[{target_node_label} stderr] {line}");
                                        let _ = std::io::stderr().flush();
                                    }
                                }
                            }
                        }
                        DaemonEvent::OpsCodeFinished {
                            exec_id,
                            target_node_label,
                            ok,
                            exit_code,
                            duration_ms,
                            timed_out,
                            cancelled,
                            error,
                            ..
                        } => {
                            if filter_exec_id.as_deref().is_some_and(|f| f != exec_id) {
                                continue;
                            }
                            println!(
                                "<== [{target_node_label}] done {exec_id} ok={ok} exit={exit_code} {duration_ms}ms{}{}{}",
                                if timed_out { " TIMED_OUT" } else { "" },
                                if cancelled { " CANCELLED" } else { "" },
                                error
                                    .as_deref()
                                    .map(|e| format!(" err={e}"))
                                    .unwrap_or_default()
                            );
                            finished_nodes.insert(target_node_label);
                            if filter_exec_id.is_some()
                                && (started_nodes.is_empty()
                                    || started_nodes.is_subset(&finished_nodes))
                            {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        }
        "run" => {
            let mut target_node: Option<String> = None;
            let mut language = OpsCodeLanguage::Python;
            let mut explicit_lang = false;
            let mut code: Option<String> = None;
            let mut cwd: Option<String> = None;
            let mut timeout_secs: Option<u64> = None;
            let mut script_args: Vec<String> = Vec::new();
            let mut i = 0;
            while i < tail.len() {
                match tail[i].as_str() {
                    "--" => {
                        script_args.extend(tail[i + 1..].iter().cloned());
                        break;
                    }
                    "--node" | "--target" => {
                        i += 1;
                        target_node = Some(
                            tail.get(i)
                                .ok_or("--node requires a value (host label, node_id, or 'all')")?
                                .clone(),
                        );
                    }
                    "--all" => {
                        target_node = Some("all".to_string());
                    }
                    "--lang" | "--language" => {
                        i += 1;
                        let raw = tail.get(i).ok_or("--lang requires a value")?;
                        language = OpsCodeLanguage::parse_loose(raw).ok_or_else(|| {
                            format!(
                                "unsupported --lang '{raw}' (use python|bash|sh|node|ruby|powershell)"
                            )
                        })?;
                        explicit_lang = true;
                    }
                    "--code" | "-c" => {
                        i += 1;
                        code = Some(tail.get(i).ok_or("--code requires script text")?.clone());
                    }
                    "--file" | "-f" => {
                        i += 1;
                        let path = tail.get(i).ok_or("--file requires a file path")?;
                        code = Some(
                            std::fs::read_to_string(path)
                                .map_err(|e| format!("failed reading script '{path}': {e}"))?,
                        );
                    }
                    "--cwd" => {
                        i += 1;
                        cwd = Some(tail.get(i).ok_or("--cwd requires a path")?.clone());
                    }
                    "--timeout" => {
                        i += 1;
                        let raw = tail.get(i).ok_or("--timeout requires seconds")?;
                        timeout_secs = Some(
                            raw.parse::<u64>()
                                .map_err(|e| format!("invalid --timeout '{raw}': {e}"))?,
                        );
                    }
                    other => {
                        if code.is_none() && !other.starts_with('-') {
                            code = Some(other.to_string());
                        } else {
                            return Err(format!("unrecognized `ops run` option '{other}'"));
                        }
                    }
                }
                i += 1;
            }
            let code = code
                .filter(|s| !s.trim().is_empty())
                .ok_or("`ops run` requires --code '<script>' or --file <path>")?;

            // If `--lang` was not explicitly specified and any targeted node lacks `python`
            // (for example `archlinux`), auto-select `bash` instead of failing with exit=127.
            if !explicit_lang
                && let Ok(cluster) = client.cluster_status().await
            {
                let target_lacks_python = match target_node.as_deref().map(str::trim) {
                    Some(t) if t.eq_ignore_ascii_case("all") => {
                        !cluster
                            .self_platform
                            .capabilities
                            .iter()
                            .any(|c| c.eq_ignore_ascii_case("python"))
                            || cluster.peers.iter().any(|p| {
                                p.online
                                    && !p
                                        .platform
                                        .capabilities
                                        .iter()
                                        .any(|c| c.eq_ignore_ascii_case("python"))
                            })
                    }
                    Some(t) if !t.is_empty() && !t.eq_ignore_ascii_case("local") => {
                        cluster.peers.iter().any(|p| {
                            (p.label.eq_ignore_ascii_case(t)
                                || p.node_id.as_str().eq_ignore_ascii_case(t))
                                && !p
                                    .platform
                                    .capabilities
                                    .iter()
                                    .any(|c| c.eq_ignore_ascii_case("python"))
                        })
                    }
                    _ => !cluster
                        .self_platform
                        .capabilities
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case("python")),
                };
                if target_lacks_python {
                    language = OpsCodeLanguage::Bash;
                }
            }

            let exec_id = format!("ops-{}", uuid::Uuid::new_v4().simple());
            let multi_node = target_node
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("all") || t.contains(','));

            // Subscribe before dispatching so streamed stdout/stderr chunks print live in real time.
            let head = client.health().await?.head_cursor;
            let mut stream = client
                .subscribe(
                    vec![SubscriptionTopic::Cluster],
                    Some(head),
                    None,
                    ClientSurface::Cli,
                )
                .await?;
            let watch_exec_id = exec_id.clone();
            let streamed_any = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let streamed_flag = std::sync::Arc::clone(&streamed_any);
            let stream_task = tokio::spawn(async move {
                while let Some(frame) = stream.recv().await {
                    if let DaemonWireFrame::Event { envelope } = frame
                        && let DaemonEvent::OpsCodeChunk {
                            exec_id,
                            target_node_label,
                            stream: kind,
                            data,
                            ..
                        } = envelope.event
                        && exec_id == watch_exec_id
                    {
                        streamed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        if multi_node {
                            for line in data.split_inclusive('\n') {
                                match kind {
                                    OpsStreamKind::Stdout => {
                                        print!("[{target_node_label}] {line}");
                                        let _ = std::io::stdout().flush();
                                    }
                                    OpsStreamKind::Stderr => {
                                        eprint!("[{target_node_label} stderr] {line}");
                                        let _ = std::io::stderr().flush();
                                    }
                                }
                            }
                        } else {
                            match kind {
                                OpsStreamKind::Stdout => {
                                    print!("{data}");
                                    let _ = std::io::stdout().flush();
                                }
                                OpsStreamKind::Stderr => {
                                    eprint!("{data}");
                                    let _ = std::io::stderr().flush();
                                }
                            }
                        }
                    }
                }
            });

            let req = OpsCodeExecRequest {
                exec_id: exec_id.clone(),
                language,
                code,
                args: script_args,
                cwd,
                timeout_secs,
                target_node,
                principal: OpsCallerPrincipal::local_admin(Some(ClientSurface::Cli), None),
            };

            let cancel_client = client.clone();
            let cancel_id = exec_id.clone();
            let batch = tokio::select! {
                res = client.run_ops_code(req) => res?,
                _ = tokio::signal::ctrl_c() => {
                    eprintln!("\nCancelling ops execution {cancel_id}...");
                    let _ = cancel_client.cancel_ops_code(&cancel_id).await;
                    stream_task.abort();
                    return Err("cancelled by user".to_string());
                }
            };

            // Give the local WS/UDS reader a brief tick to flush trailing chunks, then stop it.
            tokio::time::sleep(Duration::from_millis(40)).await;
            stream_task.abort();

            let did_stream = streamed_any.load(std::sync::atomic::Ordering::SeqCst);
            for r in &batch.results {
                if !did_stream {
                    if !r.stdout.is_empty() {
                        if multi_node {
                            for line in r.stdout.lines() {
                                println!("[{}] {line}", r.node_label);
                            }
                        } else {
                            print!("{}", r.stdout);
                        }
                    }
                    if !r.stderr.is_empty() {
                        if multi_node {
                            for line in r.stderr.lines() {
                                eprintln!("[{} stderr] {line}", r.node_label);
                            }
                        } else {
                            eprint!("{}", r.stderr);
                            if !r.stderr.ends_with('\n') {
                                eprintln!();
                            }
                        }
                    }
                }
                if let Some(ref err) = r.error {
                    let already_shown = !did_stream && r.stderr.contains(err.as_str());
                    if !already_shown {
                        eprintln!("[{}] error: {err}", r.node_label);
                    }
                }
                if multi_node || !r.ok {
                    eprintln!(
                        "--- [{}] exit={} ok={} ({}ms{}) ---",
                        r.node_label,
                        r.exit_code,
                        r.ok,
                        r.duration_ms,
                        if r.truncated { ", truncated" } else { "" }
                    );
                }
            }
            if !batch.all_ok {
                return Err(format!(
                    "ops execution {} finished with non-zero status on one or more nodes",
                    batch.exec_id
                ));
            }
            Ok(())
        }
        other => Err(format!(
            "unknown `ops` subcommand '{other}' (expected: run | watch | cancel | policy)"
        )),
    }
}

async fn cmd_cluster(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    if matches!(rest.first().map(String::as_str), Some("reconcile")) {
        let mut strategy = anvil_protocol::ReconciliationStrategy::BackupAndAdoptLeader;
        let mut i = 1usize;
        while i < rest.len() {
            match rest[i].as_str() {
                "--strategy" | "-s" => {
                    i += 1;
                    let val = rest.get(i).ok_or("--strategy requires backup|adopt|ack")?;
                    strategy = match val.to_ascii_lowercase().as_str() {
                        "backup" | "backup-and-adopt" | "backup_and_adopt_leader" => {
                            anvil_protocol::ReconciliationStrategy::BackupAndAdoptLeader
                        }
                        "adopt" | "adopt-leader" | "adopt_leader" => {
                            anvil_protocol::ReconciliationStrategy::AdoptLeader
                        }
                        "ack" | "acknowledge" => {
                            anvil_protocol::ReconciliationStrategy::Acknowledge
                        }
                        other => {
                            return Err(format!(
                                "unknown reconciliation strategy '{other}' (expected backup|adopt|ack)"
                            ));
                        }
                    };
                }
                other => {
                    return Err(format!(
                        "unexpected `cluster reconcile` argument '{other}' (usage: anvil-agentd cluster reconcile [--strategy backup|adopt|ack])"
                    ));
                }
            }
            i += 1;
        }
        let msg = client.reconcile_cluster(strategy).await?;
        println!("{msg}");
        return Ok(());
    }
    let st = client.cluster_status().await?;
    println!(
        "self:     {} ({})  role={}  term={}  policy={:?}  os={}/{}  caps=[{}]",
        st.self_node.node_id,
        st.self_node.label,
        st.role.as_str(),
        st.term,
        st.failover_policy,
        st.self_platform.os,
        st.self_platform.environment,
        st.self_platform.capabilities.join(", ")
    );
    println!(
        "leader:   {} ({})",
        st.leader_id
            .as_ref()
            .map(|id| id.as_str())
            .unwrap_or("none"),
        st.leader_addr.as_deref().unwrap_or("-")
    );
    println!("cursor:   {}", st.head_cursor);
    println!(
        "mesh:     {} (online={} ip={} dns={})",
        st.mesh.provider,
        st.mesh.online,
        st.mesh.ip.as_deref().unwrap_or("-"),
        st.mesh.dns_name.as_deref().unwrap_or("-")
    );
    if st.peers.is_empty() {
        println!("peers:    (standalone single-node cluster)");
    } else {
        println!("peers:");
        for p in st.peers {
            println!(
                "  - {} ({})  addr={}  role={}  online={}  os={}/{}  caps=[{}]  seq={}",
                p.node_id,
                p.label,
                p.advertise_addr,
                p.role,
                p.online,
                p.platform.os,
                p.platform.environment,
                p.platform.capabilities.join(", "),
                p.last_applied_seq
            );
        }
    }
    Ok(())
}

async fn cmd_pair(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut label = "remote-client".to_string();
    let mut surface = ClientSurface::Mobile;
    let mut ttl_secs = 300u64;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--label" => {
                i += 1;
                label = rest.get(i).ok_or("--label requires a value")?.clone();
            }
            "--surface" => {
                i += 1;
                surface = ClientSurface::parse_loose(
                    rest.get(i).ok_or("--surface requires a value")?,
                );
            }
            "--ttl" => {
                i += 1;
                ttl_secs = rest
                    .get(i)
                    .ok_or("--ttl requires a value")?
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --ttl: {e}"))?;
            }
            _ => {}
        }
        i += 1;
    }

    let code = client.create_pairing_code(label, surface, ttl_secs).await?;
    println!("Pairing code: {}", code.code);
    println!("Label:        {}", code.label);
    println!("Expires at:   {}", code.expires_at);
    if let Some(ep) = code.endpoint_hint {
        let base = ep.trim_end_matches('/');
        println!("Endpoint:     {base}/v1/pair/claim");
        println!("Mobile PWA:   {base}/mobile#code={}", code.code);
    }
    Ok(())
}

async fn cmd_devices(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    match rest.first().map(String::as_str) {
        Some("revoke") => {
            let id = rest
                .get(1)
                .ok_or("usage: anvil-agentd devices revoke <device-id>")?;
            let msg = client.revoke_device(id).await?;
            println!("{msg}");
        }
        _ => {
            let devices = client.list_devices().await?;
            if devices.is_empty() {
                println!("No paired devices.");
                return Ok(());
            }
            for d in devices {
                let state = if d.revoked_at.is_some() {
                    "revoked"
                } else {
                    "active"
                };
                println!(
                    "{:<18} {:<16} surface={:?}  state={}  created={}",
                    d.device_id, d.label, d.surface, state, d.created_at
                );
            }
        }
    }
    Ok(())
}

async fn cmd_contexts(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let sub = rest.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" | "ls" => {
            let frame = client
                .call(anvil_protocol::ClientRequest::ListComposableContexts, None)
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            else {
                return Err("unexpected daemon response for ListComposableContexts".into());
            };
            let contexts = val["contexts"].as_array().cloned().unwrap_or_default();
            if contexts.is_empty() {
                println!("No custom composable contexts defined yet.");
                println!("Run `anvil-agentd contexts templates` or `anvil-agentd contexts playbooks`, or open Studio -> Contexts.");
            } else {
                for c in &contexts {
                    let enabled = if c["enabled"].as_bool().unwrap_or(true) {
                        "ON "
                    } else {
                        "OFF"
                    };
                    let skills = c["skills"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    let models = c["target_models"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    let skill_part = if skills.is_empty() {
                        String::new()
                    } else {
                        format!("  skills=[{skills}]")
                    };
                    let model_part = if models.is_empty() {
                        String::new()
                    } else {
                        format!("  models=[{models}]")
                    };
                    println!(
                        "[{enabled}] {:<28} {:<10} p={:<3} scope={:<13} {}{model_part}{skill_part}",
                        c["id"].as_str().unwrap_or(""),
                        c["kind"].as_str().unwrap_or("law"),
                        c["priority"].as_i64().unwrap_or(60),
                        c["scope"].as_str().unwrap_or("global"),
                        c["name"].as_str().unwrap_or(""),
                    );
                }
            }
            if let Some(playbooks) = val["driving_playbooks"].as_array()
                && !playbooks.is_empty()
            {
                println!("\nBuilt-in Master Driving Playbooks (auto-matched by subordinate model):");
                for pb in playbooks {
                    let pid = pb["id"].as_str().unwrap_or("");
                    let custom = contexts
                        .iter()
                        .find(|c| c["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(pid)));
                    let state = match custom {
                        Some(c) if c["enabled"].as_bool().unwrap_or(true) => "CUSTOM ",
                        Some(_) => "OFF    ",
                        None => "DEFAULT",
                    };
                    let models = pb["target_models"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    let model_part = if models.is_empty() {
                        "all models".to_string()
                    } else {
                        models
                    };
                    println!(
                        "[{state}] {:<30} p={:<3} models=[{}]  {}",
                        pid,
                        pb["priority"].as_i64().unwrap_or(70),
                        model_part,
                        pb["name"].as_str().unwrap_or(""),
                    );
                }
            }
        }
        "playbooks" => {
            let frame = client
                .call(anvil_protocol::ClientRequest::ListComposableContexts, None)
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            else {
                return Err("unexpected daemon response for ListComposableContexts".into());
            };
            for pb in val["driving_playbooks"].as_array().into_iter().flatten() {
                let models = pb["target_models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_else(|| "*".to_string());
                println!(
                    "{:<30} [{:<9} p={:<3}] models=[{}] {} — {}",
                    pb["id"].as_str().unwrap_or(""),
                    pb["kind"].as_str().unwrap_or("guidance"),
                    pb["priority"].as_i64().unwrap_or(70),
                    if models.is_empty() { "*" } else { &models },
                    pb["name"].as_str().unwrap_or(""),
                    pb["description"].as_str().unwrap_or(""),
                );
            }
        }
        "templates" => {
            let frame = client
                .call(anvil_protocol::ClientRequest::ListComposableContexts, None)
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            else {
                return Err("unexpected daemon response for ListComposableContexts".into());
            };
            for t in val["templates"].as_array().into_iter().flatten() {
                println!(
                    "{:<24} [{:<9} p={:<3}] {} — {}",
                    t["id"].as_str().unwrap_or(""),
                    t["kind"].as_str().unwrap_or("law"),
                    t["priority"].as_i64().unwrap_or(60),
                    t["name"].as_str().unwrap_or(""),
                    t["description"].as_str().unwrap_or(""),
                );
            }
        }
        "add" | "upsert" => {
            let mut id = String::new();
            let mut name = String::new();
            let mut description = String::new();
            let mut kind = "law".to_string();
            let mut responsibility = "general".to_string();
            let mut scope = "global".to_string();
            let mut scope_explicit = false;
            let mut bound_projects: Vec<String> = Vec::new();
            let mut targets: Vec<String> = vec!["auto".to_string()];
            let mut target_models: Vec<String> = Vec::new();
            let mut priority: Option<i64> = None;
            let mut directive = String::new();
            let mut skills: Vec<String> = Vec::new();
            let mut enabled = true;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--id" => {
                        i += 1;
                        id = rest.get(i).ok_or("--id requires a value")?.clone();
                    }
                    "--name" => {
                        i += 1;
                        name = rest.get(i).ok_or("--name requires a value")?.clone();
                    }
                    "--desc" | "--description" => {
                        i += 1;
                        description = rest.get(i).ok_or("--description requires a value")?.clone();
                    }
                    "--kind" => {
                        i += 1;
                        kind = rest.get(i).ok_or("--kind requires a value")?.clone();
                    }
                    "--responsibility" => {
                        i += 1;
                        responsibility = rest
                            .get(i)
                            .ok_or("--responsibility requires a value")?
                            .clone();
                    }
                    "--scope" => {
                        i += 1;
                        scope = rest.get(i).ok_or("--scope requires a value")?.clone();
                        scope_explicit = true;
                    }
                    "--project" | "--projects" | "--bound-project" | "--bound-projects" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--project requires a value")?;
                        for p in raw
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if !bound_projects.iter().any(|b| b == p) {
                                bound_projects.push(p.to_string());
                            }
                        }
                    }
                    "--targets" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--targets requires a value")?;
                        targets = raw
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    "--target-models" | "--models" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--target-models requires a value")?;
                        for m in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            if !target_models.iter().any(|e| e == m) {
                                target_models.push(m.to_string());
                            }
                        }
                    }
                    "--priority" => {
                        i += 1;
                        priority = Some(
                            rest.get(i)
                                .ok_or("--priority requires a value")?
                                .parse::<i64>()
                                .map_err(|e| format!("invalid --priority: {e}"))?,
                        );
                    }
                    "--directive" => {
                        i += 1;
                        directive = rest.get(i).ok_or("--directive requires a value")?.clone();
                    }
                    "--directive-file" => {
                        i += 1;
                        let path = rest
                            .get(i)
                            .ok_or("--directive-file requires a path")?;
                        directive = std::fs::read_to_string(path)
                            .map_err(|e| format!("failed to read '{path}': {e}"))?;
                    }
                    "--skill" => {
                        i += 1;
                        skills.push(rest.get(i).ok_or("--skill requires a value")?.clone());
                    }
                    "--disabled" => {
                        enabled = false;
                    }
                    other => {
                        return Err(format!(
                            "unrecognized `contexts add` option '{other}'. Run `anvil-agentd contexts add --help` for usage."
                        ));
                    }
                }
                i += 1;
            }
            if !bound_projects.is_empty() && !scope_explicit {
                scope = "projects".to_string();
            }
            if name.trim().is_empty() || directive.trim().is_empty() {
                return Err(
                    "usage: anvil-agentd contexts add --name \"Name\" --directive \"Prompt text\" [--id slug] [--kind law|guardrail|guidance] [--scope global|projects|attached_only] [--project slug[,slug2]] [--targets auto,project_manager,builders] [--priority 70] [--skill slug]"
                        .into(),
                );
            }
            let prio = priority.unwrap_or(match kind.as_str() {
                "guardrail" => 90,
                "guidance" => 30,
                _ => 60,
            });
            let ctx_val = serde_json::json!({
                "id": id,
                "name": name,
                "description": description,
                "kind": kind,
                "responsibility": responsibility,
                "scope": scope,
                "bound_projects": bound_projects,
                "targets": targets,
                "target_models": target_models,
                "priority": prio,
                "directive": directive,
                "skills": skills,
                "enabled": enabled,
            });
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::UpsertComposableContext { context: ctx_val },
                    None,
                )
                .await?;
            match frame {
                DaemonWireFrame::Response {
                    payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                    ..
                } => {
                    println!(
                        "Saved composable context `{}` ({})",
                        val["context"]["id"].as_str().unwrap_or(""),
                        val["context"]["name"].as_str().unwrap_or(""),
                    );
                }
                DaemonWireFrame::Response {
                    error: Some(err), ..
                } => return Err(err.message),
                _ => return Err("unexpected daemon response for UpsertComposableContext".into()),
            }
        }
        "delete" | "rm" => {
            let id = rest
                .get(1)
                .ok_or("usage: anvil-agentd contexts delete <context-id>")?;
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::DeleteComposableContext {
                        context_id: id.clone(),
                    },
                    None,
                )
                .await?;
            if let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                if val["deleted"].as_bool().unwrap_or(false) {
                    println!("Deleted composable context `{id}`.");
                } else {
                    println!("Composable context `{id}` not found.");
                }
            }
        }
        "preview" => {
            let mut project_id: Option<String> = None;
            let mut target = "builders".to_string();
            let mut harness: Option<String> = None;
            let mut model: Option<String> = None;
            let mut profile_id: Option<String> = None;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" => {
                        i += 1;
                        project_id = Some(rest.get(i).ok_or("--project requires a value")?.clone());
                    }
                    "--target" | "--role" => {
                        i += 1;
                        target = rest.get(i).ok_or("--target requires a value")?.clone();
                    }
                    "--harness" => {
                        i += 1;
                        harness = Some(rest.get(i).ok_or("--harness requires a value")?.clone());
                    }
                    "--model" => {
                        i += 1;
                        model = Some(rest.get(i).ok_or("--model requires a value")?.clone());
                    }
                    "--profile" => {
                        i += 1;
                        profile_id = Some(rest.get(i).ok_or("--profile requires a value")?.clone());
                    }
                    other => {
                        return Err(format!(
                            "unrecognized `contexts preview` option '{other}'. Run `anvil-agentd contexts preview --help` for usage."
                        ));
                    }
                }
                i += 1;
            }
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::PreviewComposedContexts {
                        project_id,
                        target,
                        harness,
                        model,
                        profile_id,
                    },
                    None,
                )
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            else {
                return Err("unexpected daemon response for PreviewComposedContexts".into());
            };
            if let Some(iso) = val["isolation_summary"].as_str() {
                println!("Isolation: {iso}");
            }
            let md = val["bundle"]["prompt_markdown"].as_str().unwrap_or("");
            if md.is_empty() {
                println!("(no active composed contexts for this target)");
            } else {
                println!("\n{md}");
            }
        }
        "skills" => {
            let mut project_id: Option<String> = None;
            let mut i = 1;
            while i < rest.len() {
                if rest[i] == "--project" {
                    i += 1;
                    project_id = Some(rest.get(i).ok_or("--project requires a value")?.clone());
                }
                i += 1;
            }
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::ListAvailableSkills { project_id },
                    None,
                )
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            else {
                return Err("unexpected daemon response for ListAvailableSkills".into());
            };
            for sk in val["skills"].as_array().into_iter().flatten() {
                println!(
                    "{:<28} [{:<20}] {}",
                    sk["name"].as_str().unwrap_or(""),
                    sk["source"].as_str().unwrap_or(""),
                    sk["description"].as_str().unwrap_or(""),
                );
            }
        }
        other => {
            return Err(format!(
                "unknown contexts subcommand '{other}' (expected list|templates|add|delete|preview|skills)"
            ));
        }
    }
    Ok(())
}

fn parse_schedule_duration_secs(raw: &str) -> Result<u64, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("duration cannot be empty".into());
    }
    let (num_str, mult) = if let Some(v) = s.strip_suffix('d') {
        (v, 86_400u64)
    } else if let Some(v) = s.strip_suffix('h') {
        (v, 3_600u64)
    } else if let Some(v) = s.strip_suffix('m') {
        (v, 60u64)
    } else if let Some(v) = s.strip_suffix('s') {
        (v, 1u64)
    } else {
        (s.as_str(), 1u64)
    };
    let n: u64 = num_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid duration '{raw}' (use e.g. 60, 15m, 6h, 1d)"))?;
    n.checked_mul(mult)
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("duration '{raw}' must be > 0"))
}

fn parse_cli_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!("invalid boolean '{other}' (expected true|false)")),
    }
}

async fn cmd_schedules(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let sub = rest.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" | "ls" => {
            let mut project_id: Option<String> = None;
            let mut i = 1;
            while i < rest.len() {
                if rest[i] == "--project" {
                    i += 1;
                    project_id = Some(rest.get(i).ok_or("--project requires a value")?.clone());
                }
                i += 1;
            }
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::ListScheduledTasks { project_id },
                    None,
                )
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            else {
                return Err("unexpected daemon response for ListScheduledTasks".into());
            };
            let tasks = val["tasks"].as_array().cloned().unwrap_or_default();
            if tasks.is_empty() {
                println!("No scheduled tasks registered on the Global Scheduler.");
                println!("Add one with: anvil-agentd schedules add --project '*' --every 24h --title \"Old-file hygiene\" --prompt \"...\"");
            } else {
                for t in &tasks {
                    let enabled = if t["enabled"].as_bool().unwrap_or(true) {
                        "ON "
                    } else {
                        "OFF"
                    };
                    let pid = t["project_id"].as_str().unwrap_or("");
                    let scope = if pid == "*" {
                        "ALL (*)"
                    } else if pid == anvil_projects::SYSTEM_OPS_SCHEDULE_SCOPE {
                        "SYSTEM OPS"
                    } else {
                        pid
                    };
                    let cadence = match t["schedule"]["kind"].as_str() {
                        Some("interval") => {
                            let secs = t["schedule"]["interval_secs"].as_u64().unwrap_or(0);
                            if secs >= 86_400 && secs % 86_400 == 0 {
                                format!("every {}d", secs / 86_400)
                            } else if secs >= 3_600 && secs % 3_600 == 0 {
                                format!("every {}h", secs / 3_600)
                            } else if secs >= 60 && secs % 60 == 0 {
                                format!("every {}m", secs / 60)
                            } else {
                                format!("every {secs}s")
                            }
                        }
                        _ => "one-shot".to_string(),
                    };
                    let target = match t["target"]["kind"].as_str() {
                        Some("run_agent") => format!(
                            "agent:{}",
                            t["target"]["profile_id"].as_str().unwrap_or("?")
                        ),
                        Some("run_human_trier") => "human_trier".to_string(),
                        Some("ask_project_question") => "ask_question".to_string(),
                        Some("run_system_ops") => match t["target"]["target_node"].as_str() {
                            Some(node) if !node.trim().is_empty() => format!("ops:{node}"),
                            _ => "ops:local".to_string(),
                        },
                        _ => "ping_pm".to_string(),
                    };
                    let skip = if t["skip_if_unchanged"].as_bool().unwrap_or(false) {
                        "skip-unchanged"
                    } else {
                        "always"
                    };
                    println!(
                        "[{enabled}] {:<18} {:<16} {:<11} {:<14} {:<14} fires={:<3} {}",
                        t["id"].as_str().unwrap_or(""),
                        scope,
                        cadence,
                        target,
                        skip,
                        t["fire_count"].as_u64().unwrap_or(0),
                        t["title"].as_str().unwrap_or(""),
                    );
                }
            }
        }
        "add" | "create" | "upsert" => {
            let mut id = String::new();
            let mut project_id = "*".to_string();
            let mut title = String::new();
            let mut prompt = String::new();
            let mut interval_secs: Option<u64> = None;
            let mut after_secs: Option<u64> = None;
            let mut agent_id: Option<String> = None;
            let mut system_ops = false;
            let mut target_node: Option<String> = None;
            let mut excluded: Vec<String> = Vec::new();
            let mut skip_if_unchanged: Option<bool> = None;
            let mut required_harness: Option<String> = None;
            let mut required_model: Option<String> = None;
            let mut enabled = true;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--id" => {
                        i += 1;
                        id = rest.get(i).ok_or("--id requires a value")?.clone();
                    }
                    "--project" => {
                        i += 1;
                        project_id = rest.get(i).ok_or("--project requires a value")?.clone();
                    }
                    "--title" => {
                        i += 1;
                        title = rest.get(i).ok_or("--title requires a value")?.clone();
                    }
                    "--prompt" => {
                        i += 1;
                        prompt = rest.get(i).ok_or("--prompt requires a value")?.clone();
                    }
                    "--every" | "--interval" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--every requires a duration")?;
                        interval_secs = Some(parse_schedule_duration_secs(raw)?);
                    }
                    "--after" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--after requires a duration")?;
                        after_secs = Some(parse_schedule_duration_secs(raw)?);
                    }
                    "--agent" => {
                        i += 1;
                        agent_id = Some(rest.get(i).ok_or("--agent requires a profile_id")?.clone());
                    }
                    "--ops" | "--system-ops" => {
                        system_ops = true;
                    }
                    "--target" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--target requires a value")?;
                        if raw.eq_ignore_ascii_case("system_ops")
                            || raw.eq_ignore_ascii_case("run_system_ops")
                            || raw.eq_ignore_ascii_case("ops")
                        {
                            system_ops = true;
                        } else if !raw.eq_ignore_ascii_case("ping_project") {
                            return Err(format!(
                                "unknown --target '{raw}' (use ping_project | system_ops, or --agent <profile_id>)"
                            ));
                        }
                    }
                    "--node" => {
                        i += 1;
                        target_node = Some(rest.get(i).ok_or("--node requires a node label or ID")?.clone());
                    }
                    "--exclude" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--exclude requires a comma-separated list")?;
                        excluded = raw
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    "--skip-if-unchanged" => {
                        i += 1;
                        let raw = rest
                            .get(i)
                            .ok_or("--skip-if-unchanged requires true|false")?;
                        skip_if_unchanged = Some(parse_cli_bool(raw)?);
                    }
                    "--harness" => {
                        i += 1;
                        required_harness =
                            Some(rest.get(i).ok_or("--harness requires a value")?.clone());
                    }
                    "--model" => {
                        i += 1;
                        required_model =
                            Some(rest.get(i).ok_or("--model requires a value")?.clone());
                    }
                    "--enabled" => {
                        i += 1;
                        let raw = rest.get(i).ok_or("--enabled requires true|false")?;
                        enabled = parse_cli_bool(raw)?;
                    }
                    other => {
                        return Err(format!("unknown schedules add flag '{other}'"));
                    }
                }
                i += 1;
            }
            if title.trim().is_empty() || prompt.trim().is_empty() {
                return Err(
                    "usage: anvil-agentd schedules add --title \"...\" --prompt \"...\" (--every 24h | --after 10m) [--ops [--node ubuntu-wsl|all]] [--project '*'|<slug>] [--exclude a,b] [--agent <profile_id>] [--skip-if-unchanged true|false]"
                        .into(),
                );
            }
            if interval_secs.is_some() == after_secs.is_some() {
                return Err("provide exactly one of --every <duration> or --after <duration>".into());
            }
            let pid = if system_ops
                || project_id.trim() == anvil_projects::SYSTEM_OPS_SCHEDULE_SCOPE
                || project_id.trim().eq_ignore_ascii_case("system_ops")
            {
                system_ops = true;
                anvil_projects::SYSTEM_OPS_SCHEDULE_SCOPE.to_string()
            } else if project_id.trim().eq_ignore_ascii_case("all") {
                "*".to_string()
            } else {
                project_id.trim().to_string()
            };
            let target = if system_ops {
                anvil_projects::ScheduleTarget::RunSystemOps {
                    target_node: target_node
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                }
            } else {
                match agent_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                    Some(profile_id) => anvil_projects::ScheduleTarget::run_agent(profile_id),
                    None => anvil_projects::ScheduleTarget::PingProject,
                }
            };
            let mut task = if let Some(secs) = interval_secs {
                anvil_projects::ScheduledTask::new_interval(pid, title, prompt, secs, target)
            } else {
                anvil_projects::ScheduledTask::new_one_shot(
                    pid,
                    title,
                    prompt,
                    after_secs.unwrap_or(60),
                    target,
                )
            };
            if !id.trim().is_empty() {
                task.id = id.trim().to_string();
            }
            task.excluded_projects = excluded;
            if let Some(skip) = skip_if_unchanged {
                task.skip_if_unchanged = skip;
            }
            task.required_harness = required_harness;
            task.required_model = required_model;
            task.enabled = enabled;

            let frame = client
                .call(
                    anvil_protocol::ClientRequest::UpsertScheduledTask {
                        task: serde_json::to_value(&task).map_err(|e| e.to_string())?,
                    },
                    None,
                )
                .await?;
            if let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                let saved = &val["task"];
                println!(
                    "Saved schedule `{}` for `{}` ({}).",
                    saved["id"].as_str().unwrap_or(""),
                    saved["project_id"].as_str().unwrap_or(""),
                    saved["title"].as_str().unwrap_or(""),
                );
            }
        }
        "pause" | "resume" => {
            let tid = rest
                .get(1)
                .ok_or_else(|| format!("usage: anvil-agentd schedules {sub} <task-id>"))?;
            let list_frame = client
                .call(
                    anvil_protocol::ClientRequest::ListScheduledTasks { project_id: None },
                    None,
                )
                .await?;
            let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = list_frame
            else {
                return Err("unexpected daemon response for ListScheduledTasks".into());
            };
            let mut found = val["tasks"]
                .as_array()
                .and_then(|arr| arr.iter().find(|t| t["id"].as_str() == Some(tid.as_str())))
                .cloned()
                .ok_or_else(|| format!("scheduled task `{tid}` not found"))?;
            let want_enabled = sub == "resume";
            if let Some(obj) = found.as_object_mut() {
                obj.insert("enabled".to_string(), serde_json::Value::Bool(want_enabled));
                obj.insert(
                    "updated_at".to_string(),
                    serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
                );
            }
            let _ = client
                .call(
                    anvil_protocol::ClientRequest::UpsertScheduledTask { task: found },
                    None,
                )
                .await?;
            println!(
                "{} schedule `{tid}`.",
                if want_enabled { "Resumed" } else { "Paused" }
            );
        }
        "fire" => {
            let tid = rest
                .get(1)
                .ok_or("usage: anvil-agentd schedules fire <task-id>")?;
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::FireScheduledTask {
                        task_id: tid.clone(),
                    },
                    None,
                )
                .await?;
            if let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                let projects = val["dispatched_projects"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| val["project_id"].as_str().unwrap_or("").to_string());
                println!("Fired schedule `{tid}` -> [{projects}].");
            }
        }
        "delete" | "rm" => {
            let tid = rest
                .get(1)
                .ok_or("usage: anvil-agentd schedules delete <task-id>")?;
            let frame = client
                .call(
                    anvil_protocol::ClientRequest::DeleteScheduledTask {
                        task_id: tid.clone(),
                    },
                    None,
                )
                .await?;
            if let DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                if val["deleted"].as_bool().unwrap_or(false) {
                    println!("Deleted schedule `{tid}`.");
                } else {
                    println!("Schedule `{tid}` not found.");
                }
            }
        }
        other => {
            return Err(format!(
                "unknown schedules subcommand '{other}' (expected list|add|pause|resume|fire|delete)"
            ));
        }
    }
    Ok(())
}

async fn cmd_profile(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let sub = rest.first().map(String::as_str).unwrap_or("list");
    let sub_args = if rest.len() > 1 { &rest[1..] } else { &[] };

    match sub {
        "list" | "ls" => {
            let catalog = client.list_profiles().await?;
            println!(
                "Active profile: {} ({})  [state_epoch={}]",
                catalog.active_profile_name, catalog.active_profile_id, catalog.state_epoch
            );
            println!("\nProfiles ({}):", catalog.profiles.len());
            for p in &catalog.profiles {
                let marker = if p.is_active { "*" } else { " " };
                let def = if p.is_default { " [default]" } else { "" };
                println!(
                    "  {marker} {:<24} {} ({}p, {} items, {} msgs, {} ctx, {} ev){}",
                    p.id,
                    p.name,
                    p.summary.project_count,
                    p.summary.work_item_count,
                    p.summary.message_count,
                    p.summary.context_count,
                    p.summary.event_count,
                    def
                );
            }
            if !catalog.snapshots.is_empty() {
                println!("\nSnapshots ({}):", catalog.snapshots.len());
                for s in &catalog.snapshots {
                    println!(
                        "    {:<28} {}  [from {} · {}p {} msgs {} ev]",
                        s.id,
                        s.name,
                        s.source_profile_name,
                        s.summary.project_count,
                        s.summary.message_count,
                        s.summary.event_count
                    );
                }
            }
        }
        "create" | "new" => {
            let mut name = String::new();
            let mut description: Option<String> = None;
            let mut tags: Vec<String> = Vec::new();
            let mut seed_mode = anvil_protocol::ProfileSeedMode::Blank;
            let mut source_profile_id: Option<String> = None;
            let mut source_snapshot_id: Option<String> = None;
            let mut switch_immediately = false;
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--description" | "--desc" => {
                        i += 1;
                        description = sub_args.get(i).cloned();
                    }
                    "--tag" => {
                        i += 1;
                        if let Some(t) = sub_args.get(i) {
                            tags.push(t.clone());
                        }
                    }
                    "--seed" | "--mode" => {
                        i += 1;
                        let raw = sub_args
                            .get(i)
                            .ok_or("--seed requires blank|fixtures|clone|profile|snapshot")?;
                        seed_mode = anvil_protocol::ProfileSeedMode::parse_loose(raw)
                            .ok_or_else(|| format!("unknown --seed mode '{raw}'"))?;
                    }
                    "--from-profile" => {
                        i += 1;
                        source_profile_id = sub_args.get(i).cloned();
                        seed_mode = anvil_protocol::ProfileSeedMode::CloneProfile;
                    }
                    "--from-snapshot" => {
                        i += 1;
                        source_snapshot_id = sub_args.get(i).cloned();
                        seed_mode = anvil_protocol::ProfileSeedMode::FromSnapshot;
                    }
                    "--switch" => {
                        switch_immediately = true;
                    }
                    other if name.is_empty() && !other.starts_with("--") => {
                        name = other.to_string();
                    }
                    other => return Err(format!("unexpected profile create arg '{other}'")),
                }
                i += 1;
            }
            if name.trim().is_empty() {
                return Err(
                    "usage: anvil-agentd profile create <NAME> [--seed blank|fixtures|clone] [--from-snapshot ID] [--switch]"
                        .to_string(),
                );
            }
            let catalog = client
                .create_profile(
                    name,
                    description,
                    tags,
                    seed_mode,
                    source_profile_id,
                    source_snapshot_id,
                    switch_immediately,
                )
                .await?;
            println!(
                "Profile created. Active: {} ({}) · total profiles: {}",
                catalog.active_profile_name,
                catalog.active_profile_id,
                catalog.profiles.len()
            );
        }
        "switch" | "use" => {
            let id = sub_args
                .first()
                .ok_or("usage: anvil-agentd profile switch <PROFILE_ID>")?;
            let catalog = client.switch_profile(id).await?;
            println!(
                "Switched active profile to {} ({}) [state_epoch={}]",
                catalog.active_profile_name, catalog.active_profile_id, catalog.state_epoch
            );
        }
        "delete" | "rm" => {
            let id = sub_args
                .first()
                .ok_or("usage: anvil-agentd profile delete <PROFILE_ID>")?;
            let catalog = client.delete_profile(id).await?;
            println!(
                "Deleted profile '{id}'. Remaining profiles: {}",
                catalog.profiles.len()
            );
        }
        "snapshot" | "snap" | "capture" => {
            let mut name: Option<String> = None;
            let mut description: Option<String> = None;
            let mut tags: Vec<String> = Vec::new();
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--description" | "--desc" => {
                        i += 1;
                        description = sub_args.get(i).cloned();
                    }
                    "--tag" => {
                        i += 1;
                        if let Some(t) = sub_args.get(i) {
                            tags.push(t.clone());
                        }
                    }
                    other if name.is_none() && !other.starts_with("--") => {
                        name = Some(other.to_string());
                    }
                    other => return Err(format!("unexpected profile snapshot arg '{other}'")),
                }
                i += 1;
            }
            let snap = client.capture_snapshot(name, description, tags).await?;
            println!(
                "Captured snapshot '{}' ({}) from {} ({} projects, {} items, {} msgs, {} ev)",
                snap.name,
                snap.id,
                snap.source_profile_name,
                snap.summary.project_count,
                snap.summary.work_item_count,
                snap.summary.message_count,
                snap.summary.event_count
            );
        }
        "snapshots" => {
            let catalog = client.list_profiles().await?;
            if catalog.snapshots.is_empty() {
                println!("No snapshots saved yet. Run `anvil-agentd profile snapshot \"<name>\"`.");
            } else {
                for s in &catalog.snapshots {
                    println!(
                        "{:<28} {}  [from {} · {}p {} items {} msgs {} ctx {} ev]",
                        s.id,
                        s.name,
                        s.source_profile_name,
                        s.summary.project_count,
                        s.summary.work_item_count,
                        s.summary.message_count,
                        s.summary.context_count,
                        s.summary.event_count
                    );
                }
            }
        }
        "restore" | "revisit" => {
            let mut snapshot_id = String::new();
            let mut backup_current = false;
            for arg in sub_args {
                match arg.as_str() {
                    "--backup" => backup_current = true,
                    other if snapshot_id.is_empty() && !other.starts_with("--") => {
                        snapshot_id = other.to_string();
                    }
                    other => return Err(format!("unexpected profile restore arg '{other}'")),
                }
            }
            if snapshot_id.is_empty() {
                return Err(
                    "usage: anvil-agentd profile restore <SNAPSHOT_ID> [--backup]".to_string(),
                );
            }
            let catalog = client.restore_snapshot(&snapshot_id, backup_current).await?;
            println!(
                "Restored snapshot '{}' into active profile {} ({}) [state_epoch={}]",
                snapshot_id,
                catalog.active_profile_name,
                catalog.active_profile_id,
                catalog.state_epoch
            );
        }
        "delete-snapshot" | "rm-snapshot" => {
            let id = sub_args
                .first()
                .ok_or("usage: anvil-agentd profile delete-snapshot <SNAPSHOT_ID>")?;
            let catalog = client.delete_snapshot(id).await?;
            println!(
                "Deleted snapshot '{id}'. Remaining snapshots: {}",
                catalog.snapshots.len()
            );
        }
        other => {
            return Err(format!(
                "unknown profile subcommand '{other}' (expected list|create|switch|delete|snapshot|snapshots|restore|delete-snapshot)"
            ));
        }
    }
    Ok(())
}

fn cmd_systemd_unit(args: Vec<String>) -> Result<(), String> {
    let cfg = parse_daemon_config(&args)?;
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "anvil-agentd".to_string());
    let data_dir = cfg
        .data_dir
        .unwrap_or_else(default_data_dir)
        .display()
        .to_string();
    let port = cfg
        .http_bind
        .map(|a| a.port())
        .unwrap_or(DEFAULT_HTTP_PORT);
    println!(
        r#"[Unit]
Description=Anvil Agents Background Daemon (anvil-agentd)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={exe} run --data-dir {data_dir} --mesh {mesh} --http-bind 127.0.0.1:{port}
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target"#,
        mesh = cfg.mesh_provider
    );
    Ok(())
}

async fn cmd_doctor(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let report = client.get_cluster_doctor().await?;
    if rest.iter().any(|arg| arg == "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
        if report.failures > 0 {
            return Err(format!(
                "cluster doctor reported {} failure(s)",
                report.failures
            ));
        }
        return Ok(());
    }
    println!(
        "Cluster {} ({} passed, {} warnings, {} failures)",
        report.overall_status.as_str(),
        report.passed,
        report.warnings,
        report.failures,
    );
    println!(
        "Profile {} · epoch {} · {}",
        report.active_profile_id, report.state_epoch, report.generated_at
    );
    for check in report.checks {
        let node = check.node.map(|node| format!(" [{node}]")).unwrap_or_default();
        println!(
            "[{}] {}{} — {}",
            check.severity.as_str(), check.title, node, check.summary
        );
        if let Some(hint) = check.remediation {
            println!("  Remediation: {hint}");
        }
    }
    if report.failures > 0 {
        return Err(format!(
            "cluster doctor reported {} failure(s)",
            report.failures
        ));
    }
    Ok(())
}

async fn cmd_quotas(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let refresh = rest.iter().any(|a| a == "--refresh" || a == "-r");
    let json_out = rest.iter().any(|a| a == "--json");
    let snap = client.inspect_subscription_quotas(refresh).await?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }
    println!(
        "Subscription Quotas (fetched={} cached={}):",
        snap.fetched_at, snap.cached
    );
    for sub in &snap.subscriptions {
        let plan_part = sub
            .plan
            .as_deref()
            .map(|p| format!(" [{p}]"))
            .unwrap_or_default();
        let acct_part = sub
            .account
            .as_deref()
            .map(|a| format!(" ({a})"))
            .unwrap_or_default();
        println!(
            "  {} ({}){} {} — status={} via {}",
            sub.display_name,
            sub.harnesses.join("/"),
            plan_part,
            acct_part,
            sub.status,
            sub.source_node
        );
        for w in &sub.windows {
            let reset = w
                .resets_at
                .as_deref()
                .map(|r| format!("  resets {r}"))
                .unwrap_or_default();
            if sub.status == "error" && !w.metered {
                println!(
                    "    - {:<28} auth required (unavailable){}",
                    w.label, reset
                );
            } else {
                println!(
                    "    - {:<28} {:>5.1}% left ({:.1}% used){}",
                    w.label, w.remaining_percent, w.used_percent, reset
                );
            }
        }
        if let Some(bal) = sub.credits_balance {
            println!("    - Credits balance: {:.2}", bal);
        }
        if let Some(err) = &sub.error {
            println!("    - note: {err}");
        }
    }
    Ok(())
}

async fn cmd_resources(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let mut target_node = None;
    let mut json_out = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--node" | "-n" => {
                i += 1;
                if let Some(v) = rest.get(i) {
                    target_node = Some(v.clone());
                }
            }
            "--json" => json_out = true,
            _ => {}
        }
        i += 1;
    }
    let snap = client.inspect_node_resources(target_node).await?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }
    println!("Cluster Node Resources (sampled={}):", snap.sampled_at);
    for n in &snap.nodes {
        if !n.online {
            println!(
                "  {} ({}) [{}] — OFFLINE",
                n.node_label, n.node_id, n.role
            );
            continue;
        }
        let cpu = n
            .cpu_usage_percent
            .map(|c| format!("{c:.1}%"))
            .unwrap_or_else(|| "n/a".to_string());
        let load = match (n.load_avg_1m, n.load_avg_5m, n.load_avg_15m) {
            (Some(a), Some(b), Some(c)) => format!("{a:.2}/{b:.2}/{c:.2}"),
            _ => "n/a".to_string(),
        };
        let builders = match n.canonical_active_builders() {
            None => "unavailable".to_string(),
            Some(count) if n.active_harnesses.is_empty() => format!("{count}"),
            Some(count) => format!("{count} ({})", n.active_harnesses.join(",")),
        };
        let disk_str = match n.canonical_disk_available_percent() {
            None => "n/a".to_string(),
            Some(disk_avail_pct) => {
                let reserved_gib = n.canonical_disk_reserved_gib();
                let used_note = n
                    .canonical_disk_actual_used_percent()
                    .map(|u| format!(", {u:.1}% used"))
                    .unwrap_or_default();
                let reserved_note = if reserved_gib >= 0.5 {
                    format!(", {:.1} GiB reserved", reserved_gib)
                } else {
                    String::new()
                };
                format!(
                    "{:.1}/{:.1} GiB avail ({:.1}% free{}{} on {})",
                    n.disk_available_gib,
                    n.disk_total_gib,
                    disk_avail_pct,
                    used_note,
                    reserved_note,
                    n.disk_path
                )
            }
        };
        let shared_note = if n.shared_hardware_peers.is_empty() {
            String::new()
        } else {
            format!("  [shared CPU/RAM with: {}]", n.shared_hardware_peers.join(", "))
        };
        println!(
            "  {} [{}] ({} vCPU)  CPU={}  load={}  RAM={:.1}/{:.1} GiB ({:.1}%)  Disk={}  builders={}{}",
            n.node_label,
            n.role,
            n.logical_cpus,
            cpu,
            load,
            n.mem_used_mib as f64 / 1024.0,
            n.mem_total_mib as f64 / 1024.0,
            n.mem_used_percent,
            disk_str,
            builders,
            shared_note
        );
    }
    let multi_pools: Vec<_> = snap
        .shared_host_pools
        .iter()
        .filter(|p| p.member_node_ids.len() > 1)
        .collect();
    if !multi_pools.is_empty() {
        println!("Shared Physical Hardware Pools (deduplicated CPU/RAM, independent disks):");
        for pool in multi_pools {
            let cpu = pool
                .cpu_usage_percent
                .map(|c| format!("{c:.1}%"))
                .unwrap_or_else(|| "n/a".into());
            println!(
                "  {} [{}] — {} vCPU (CPU={}), RAM {:.1}/{:.1} GiB, combined builders={}, {} independent filesystems",
                pool.physical_host_label,
                pool.member_node_labels.join(" + "),
                pool.logical_cpus,
                cpu,
                pool.mem_used_mib as f64 / 1024.0,
                pool.mem_total_mib as f64 / 1024.0,
                pool.combined_active_builders,
                pool.independent_disks_count
            );
        }
    }
    Ok(())
}

async fn cmd_inbox(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    if rest.first().map(String::as_str) == Some("dismiss") {
        let entry_id = rest
            .get(1)
            .ok_or_else(|| "usage: anvil-agentd inbox dismiss <entry-id> [--snooze-secs N]".to_string())?;
        let mut snooze_secs: Option<u64> = None;
        let mut i = 2;
        while i < rest.len() {
            if rest[i] == "--snooze-secs" && i + 1 < rest.len() {
                snooze_secs = rest[i + 1].parse::<u64>().ok();
                i += 2;
            } else {
                i += 1;
            }
        }
        let msg = client
            .dismiss_inbox_entry(entry_id, None, snooze_secs)
            .await?;
        println!("{msg}");
        return Ok(());
    }
    if rest.first().map(String::as_str) == Some("curate") {
        let force = rest.iter().any(|a| a == "--force") || !rest.iter().any(|a| a == "--no-force");
        let as_json = rest.iter().any(|a| a == "--json");
        let inbox = client.trigger_inbox_curation(force).await?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&inbox).map_err(|e| e.to_string())?
            );
            return Ok(());
        }
        println!(
            "Inbox Steward pass complete: {} active item(s), {} curated/hidden.",
            inbox.total_count,
            inbox.curated_entries.len()
        );
        if let Some(st) = inbox.steward_status.as_ref()
            && let Some(ref summary) = st.last_summary
        {
            println!("  Steward ({}): {summary}", st.active_model.as_deref().unwrap_or("default"));
        }
        return Ok(());
    }
    if rest.first().map(String::as_str) == Some("restore") {
        let entry_id = rest
            .get(1)
            .ok_or_else(|| "usage: anvil-agentd inbox restore <entry-id>".to_string())?;
        let inbox = client.restore_inbox_curation(entry_id).await?;
        println!(
            "Restored '{entry_id}' (pinned against re-curation). Active inbox items: {}.",
            inbox.total_count
        );
        return Ok(());
    }
    if rest.first().map(String::as_str) == Some("audit") {
        let as_json = rest.iter().any(|a| a == "--json");
        let inbox = client.get_execution_inbox().await?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&inbox.curated_entries).map_err(|e| e.to_string())?
            );
            return Ok(());
        }
        println!(
            "Curated by Inbox Steward: {} item(s)",
            inbox.curated_entries.len()
        );
        for (idx, rec) in inbox.curated_entries.iter().enumerate() {
            println!(
                "  {}. [{:?}] {} — {} ({})",
                idx + 1,
                rec.decision_kind,
                rec.original_title.as_deref().unwrap_or(&rec.entry_id),
                rec.reason,
                rec.entry_id
            );
        }
        return Ok(());
    }
    let as_json = rest.iter().any(|a| a == "--json");
    let inbox = client.get_execution_inbox().await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&inbox).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    println!(
        "Execution Inbox: {} total ({} critical/high, {} curated by Steward)",
        inbox.total_count,
        inbox.critical_count,
        inbox.curated_entries.len()
    );
    if let Some(st) = inbox.steward_status.as_ref() {
        println!(
            "  Steward: enabled={} · model={} · passes={} · zero-LLM skips={}",
            st.enabled,
            st.active_model.as_deref().unwrap_or("default"),
            st.total_passes,
            st.total_zero_llm_skips
        );
    }
    if inbox.entries.is_empty() {
        println!("  Inbox zero — nothing currently requires your attention.");
        return Ok(());
    }
    for (idx, e) in inbox.entries.iter().enumerate() {
        let proj = e
            .project_id
            .as_deref()
            .map(|p| format!(" [{p}]"))
            .unwrap_or_default();
        let acts: Vec<&str> = e.actions.iter().map(|a| a.label.as_str()).collect();
        println!(
            "  {}. [{:?}] {:?}{} {} ({})",
            idx + 1,
            e.severity,
            e.category,
            proj,
            e.title,
            e.id
        );
        if !e.summary.trim().is_empty() {
            println!("     {}", e.summary.trim());
        }
        if !acts.is_empty() {
            println!("     Actions: {}", acts.join(" | "));
        }
    }
    Ok(())
}

async fn cmd_push(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let sub = rest.first().map(String::as_str).unwrap_or("status");
    let sub_args = if rest.is_empty() { &[][..] } else { &rest[1..] };

    match sub {
        "status" => {
            let as_json = sub_args.iter().any(|a| a == "--json");
            let (apns, _) = client.get_push_status().await?;
            let devices = client.list_push_devices().await.unwrap_or_default();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "apns": apns,
                        "devices": devices,
                    }))
                    .map_err(|e| e.to_string())?
                );
                return Ok(());
            }
            println!("APNs Push Status:");
            println!("  Configured:         {}", apns.configured);
            if let Some(src) = apns.source.as_deref() {
                println!("  Source:             {src}");
            }
            if let Some(tid) = apns.team_id.as_deref() {
                println!("  Team ID:            {tid}");
            }
            if let Some(kid) = apns.key_id.as_deref() {
                println!("  Key ID:             {kid}");
            }
            println!("  Bundle ID:          {}", apns.bundle_id);
            println!("  Default Env:        {}", apns.default_environment.as_str());
            println!("  Registered Devices: {}", apns.registered_device_count);
            if let Some(ts) = apns.last_delivery_at {
                println!("  Last Delivery:      {}", ts.to_rfc3339());
            }
            if let Some(err) = apns.last_delivery_error.as_deref() {
                println!("  Last Error:         {err}");
            }
            if !apns.configured {
                println!("\nConfigure direct APNs push with:");
                println!("  anvil-agentd push configure-apns --key-id <KEY_ID> --team-id CS54B27626 --key-file /path/to/AuthKey_<KEY_ID>.p8");
            }
            Ok(())
        }
        "configure-apns" | "configure" => {
            let mut key_id = String::new();
            let mut team_id = String::new();
            let mut bundle_id = anvil_protocol::DEFAULT_IOS_BUNDLE_ID.to_string();
            let mut key_file: Option<String> = None;
            let mut env = anvil_protocol::ApnsEnvironment::Production;
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--key-id" if i + 1 < sub_args.len() => {
                        key_id = sub_args[i + 1].clone();
                        i += 2;
                    }
                    "--team-id" if i + 1 < sub_args.len() => {
                        team_id = sub_args[i + 1].clone();
                        i += 2;
                    }
                    "--bundle-id" if i + 1 < sub_args.len() => {
                        bundle_id = sub_args[i + 1].clone();
                        i += 2;
                    }
                    "--key-file" | "--p8" if i + 1 < sub_args.len() => {
                        key_file = Some(sub_args[i + 1].clone());
                        i += 2;
                    }
                    "--env" | "--environment" if i + 1 < sub_args.len() => {
                        env = anvil_protocol::ApnsEnvironment::parse_loose(&sub_args[i + 1])
                            .ok_or_else(|| {
                                format!(
                                    "invalid --env '{}' (expected production or sandbox)",
                                    sub_args[i + 1]
                                )
                            })?;
                        i += 2;
                    }
                    other => {
                        return Err(format!(
                            "unknown argument '{other}'. Usage: anvil-agentd push configure-apns --key-id <ID> --team-id <TEAM> --key-file <AuthKey.p8> [--bundle-id io.hazyforge.anvilchat] [--env production|sandbox]"
                        ));
                    }
                }
            }
            let key_path = key_file.ok_or_else(|| {
                "missing --key-file <AuthKey.p8>. Usage: anvil-agentd push configure-apns --key-id <ID> --team-id <TEAM> --key-file <AuthKey.p8>".to_string()
            })?;
            let private_key_pem = std::fs::read_to_string(&key_path)
                .map_err(|e| format!("failed reading --key-file '{key_path}': {e}"))?;
            let apns = client
                .configure_apns(anvil_protocol::ApnsConfigInputDto {
                    key_id,
                    team_id,
                    bundle_id,
                    private_key_pem: Some(private_key_pem),
                    private_key_path: None,
                    default_environment: env,
                })
                .await?;
            println!(
                "Configured APNs push: key_id={} team_id={} bundle_id={} env={} (active devices: {})",
                apns.key_id.as_deref().unwrap_or("-"),
                apns.team_id.as_deref().unwrap_or("-"),
                apns.bundle_id,
                apns.default_environment.as_str(),
                apns.registered_device_count,
            );
            Ok(())
        }
        "devices" | "list" => {
            let as_json = sub_args.iter().any(|a| a == "--json");
            let devices = client.list_push_devices().await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&devices).map_err(|e| e.to_string())?
                );
                return Ok(());
            }
            if devices.is_empty() {
                println!("No iOS push devices registered yet.");
                return Ok(());
            }
            println!("Registered Push Devices ({}):", devices.len());
            for dev in devices {
                let cats: Vec<&str> = dev
                    .preferences
                    .categories
                    .iter()
                    .map(|c| c.short_label())
                    .collect();
                println!(
                    "  - {} ({}) · env={} · token=…{} · enabled={}{}",
                    dev.device_label,
                    dev.device_id,
                    dev.environment.as_str(),
                    dev.token_suffix,
                    dev.preferences.enabled,
                    if dev.invalidated { " [INVALIDATED]" } else { "" }
                );
                println!(
                    "    categories=[{}] · min_severity={:?}",
                    cats.join(", "),
                    dev.preferences.min_severity
                );
                if let Some(lp) = dev.last_pushed_at {
                    println!("    last_pushed_at={}", lp.to_rfc3339());
                }
                if let Some(err) = dev.last_error.as_deref() {
                    println!("    last_error={err}");
                }
            }
            Ok(())
        }
        "test" => {
            let mut device_id: Option<String> = None;
            let mut title: Option<String> = None;
            let mut body: Option<String> = None;
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--device" if i + 1 < sub_args.len() => {
                        device_id = Some(sub_args[i + 1].clone());
                        i += 2;
                    }
                    "--title" if i + 1 < sub_args.len() => {
                        title = Some(sub_args[i + 1].clone());
                        i += 2;
                    }
                    "--body" if i + 1 < sub_args.len() => {
                        body = Some(sub_args[i + 1].clone());
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            let res = client.send_test_push(device_id, title, body).await?;
            println!(
                "Test push result: delivered {}/{} device(s).",
                res.delivered, res.attempted
            );
            for err in &res.errors {
                println!("  error: {err}");
            }
            if res.delivered == 0 && !res.errors.is_empty() {
                return Err(res.errors.join("; "));
            }
            Ok(())
        }
        other => Err(format!(
            "unknown push subcommand '{other}'. Usage: anvil-agentd push <status|configure-apns|devices|test>"
        )),
    }
}

async fn cmd_goals(args: Vec<String>) -> Result<(), String> {
    let (client, rest) = build_client_from_args(&args)?;
    let sub = rest.first().map(String::as_str).unwrap_or("list");
    let sub_args = if rest.is_empty() { &[][..] } else { &rest[1..] };

    match sub {
        "list" | "ls" | "status" => {
            let ov = client.goal_director_overview(7).await?;
            println!(
                "Quota Strategist: enabled={} | pacing={} (cram={}h, floor={:.0}%->{:.0}%@{}h, entropy<={}) | idle={} ({}s, {} active builders) | veto={}s | eval={}s | max_runs={}",
                ov.config.enabled,
                ov.config.pacing_mode.as_str(),
                ov.config.cram_window_hours,
                ov.config.reserve_floor_percent,
                ov.config.final_reserve_floor_percent,
                ov.config.target_landing_buffer_hours,
                ov.config.entropy_ceiling.as_str(),
                ov.cluster_idle,
                ov.idle_secs,
                ov.active_builders_count,
                ov.config.veto_window_secs,
                ov.config.evaluation_interval_secs,
                ov.config.max_concurrent_goal_runs
            );
            if let Some(ref s) = ov.config.last_decision_summary {
                println!("  last decision: {s}");
            }
            let pending: Vec<_> = ov.dispatches.iter().filter(|d| d.status.is_pending()).collect();
            if !pending.is_empty() {
                println!("\nPending Pre-Flight Dispatches ({}):", pending.len());
                for d in pending {
                    let mode_tag = match d.dispatch_mode {
                        anvil_protocol::QuotaDispatchMode::QaPass => format!(
                            "qa:{}",
                            d.target_agent_profile_id.as_deref().unwrap_or("human-trier")
                        ),
                        anvil_protocol::QuotaDispatchMode::SpecialistRun => format!(
                            "spec:{}",
                            d.target_agent_profile_id.as_deref().unwrap_or("agent")
                        ),
                        anvil_protocol::QuotaDispatchMode::PmReviewBrief => "pm_brief".to_string(),
                    };
                    println!(
                        "  {} [{} · {}] {} -> {} ({} / {}) exec_at={:?}",
                        d.id,
                        d.status.as_str(),
                        mode_tag,
                        d.title,
                        d.project_id,
                        d.provider,
                        d.required_harness,
                        d.execute_at
                    );
                }
            }
            if !ov.project_allocations.is_empty() {
                println!("\nProject Priority Shares (soft · never a hard cap):");
                for a in &ov.project_allocations {
                    let cfg_label = a
                        .configured_share_percent
                        .map(|v| format!("set={v:.0}%"))
                        .unwrap_or_else(|| "auto".to_string());
                    let deficit_sign = if a.deficit_percent >= 0.0 { "+" } else { "" };
                    let abs_label = a.absorption.as_str();
                    println!(
                        "  #{} {:<18} [{:<9}] target={:5.1}% ({:<8}) | 7d_goal={:5.1}% ({} runs) | deficit={}{:.1}%{}",
                        a.priority_rank,
                        a.project_id,
                        abs_label,
                        a.effective_target_percent,
                        cfg_label,
                        a.actual_goal_share_percent,
                        a.recent_goal_dispatches,
                        deficit_sign,
                        a.deficit_percent,
                        if a.emphasis.is_empty() {
                            String::new()
                        } else {
                            format!(" | {}", a.emphasis)
                        }
                    );
                }
            }
            println!("\nGlobal Goals ({}):", ov.goals.len());
            for g in &ov.goals {
                let scope = if g.target_projects.is_empty() {
                    "*".to_string()
                } else {
                    g.target_projects.join(",")
                };
                println!(
                    "  {} [{} · {} · p={} · {}] {} (scope={}, runs={}, done={}, vetoed={})",
                    g.id,
                    g.status.as_str(),
                    g.kind.as_str(),
                    g.priority,
                    g.autonomy.as_str(),
                    g.title,
                    scope,
                    g.dispatch_count,
                    g.completed_count,
                    g.vetoed_count
                );
            }
            Ok(())
        }
        "add" => {
            let mut title = String::new();
            let mut description = String::new();
            let mut kind = anvil_protocol::GlobalGoalKind::Evergreen;
            let mut autonomy = anvil_protocol::GoalAutonomyMode::Immediate;
            let mut priority: i32 = 10;
            let mut projects: Vec<String> = vec!["*".to_string()];
            let mut providers: Vec<String> = Vec::new();
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--title" => {
                        i += 1;
                        title = sub_args.get(i).ok_or("--title requires a value")?.clone();
                    }
                    "--desc" | "--description" => {
                        i += 1;
                        description = sub_args.get(i).ok_or("--desc requires a value")?.clone();
                    }
                    "--kind" => {
                        i += 1;
                        kind = match sub_args.get(i).map(String::as_str) {
                            Some("milestone") => anvil_protocol::GlobalGoalKind::Milestone,
                            _ => anvil_protocol::GlobalGoalKind::Evergreen,
                        };
                    }
                    "--autonomy" => {
                        i += 1;
                        let raw = sub_args
                            .get(i)
                            .ok_or("--autonomy requires immediate|pre_flight_veto|propose_only")?;
                        autonomy = anvil_protocol::GoalAutonomyMode::parse_loose(raw)
                            .ok_or("invalid --autonomy (expected immediate, pre_flight_veto, or propose_only)")?;
                    }
                    "--priority" => {
                        i += 1;
                        priority = sub_args
                            .get(i)
                            .ok_or("--priority requires a number")?
                            .parse()
                            .map_err(|_| "invalid --priority")?;
                    }
                    "--projects" => {
                        i += 1;
                        projects = sub_args
                            .get(i)
                            .ok_or("--projects requires a comma-separated list")?
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    "--providers" => {
                        i += 1;
                        providers = sub_args
                            .get(i)
                            .ok_or("--providers requires a comma-separated list")?
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    other if title.is_empty() && !other.starts_with('-') => {
                        title = other.to_string();
                    }
                    _ => {}
                }
                i += 1;
            }
            if title.trim().is_empty() {
                return Err("usage: anvil-agentd goals add \"<title>\" [--desc TEXT] [--kind evergreen|milestone] [--projects *,proj] [--priority 10]".to_string());
            }
            let saved = client
                .upsert_global_goal(anvil_protocol::GlobalGoalDto {
                    id: String::new(),
                    title,
                    description,
                    kind,
                    status: anvil_protocol::GlobalGoalStatus::Active,
                    priority,
                    target_projects: projects,
                    excluded_projects: Vec::new(),
                    preferred_providers: providers,
                    preferred_harnesses: Vec::new(),
                    autonomy,
                    trigger: None,
                    cooldown_secs: 1800,
                    last_dispatched_at: None,
                    dispatch_count: 0,
                    completed_count: 0,
                    vetoed_count: 0,
                    progress_notes: Vec::new(),
                    created_at: chrono::Utc::now(),
                    updated_at: chrono::Utc::now(),
                })
                .await?;
            println!("Saved Global Goal {} — {}", saved.id, saved.title);
            Ok(())
        }
        "pause" | "resume" | "achieve" => {
            let goal_id = sub_args
                .first()
                .ok_or_else(|| format!("usage: anvil-agentd goals {sub} <goal-id>"))?;
            let ov = client.goal_director_overview(7).await?;
            let mut g = ov
                .goals
                .into_iter()
                .find(|g| g.id == *goal_id)
                .ok_or_else(|| format!("Global Goal `{goal_id}` not found"))?;
            g.status = match sub {
                "pause" => anvil_protocol::GlobalGoalStatus::Paused,
                "achieve" => anvil_protocol::GlobalGoalStatus::Achieved,
                _ => anvil_protocol::GlobalGoalStatus::Active,
            };
            let saved = client.upsert_global_goal(g).await?;
            println!("Updated {} -> {}", saved.id, saved.status.as_str());
            Ok(())
        }
        "autonomy" => {
            let goal_id = sub_args
                .first()
                .ok_or("usage: anvil-agentd goals autonomy <goal-id> <immediate|pre_flight_veto|propose_only>")?;
            let mode_raw = sub_args
                .get(1)
                .ok_or("usage: anvil-agentd goals autonomy <goal-id> <immediate|pre_flight_veto|propose_only>")?;
            let mode = anvil_protocol::GoalAutonomyMode::parse_loose(mode_raw).ok_or(
                "invalid autonomy mode (expected immediate, pre_flight_veto, or propose_only)",
            )?;
            let ov = client.goal_director_overview(7).await?;
            let mut g = ov
                .goals
                .into_iter()
                .find(|g| g.id == *goal_id)
                .ok_or_else(|| format!("Global Goal `{goal_id}` not found"))?;
            g.autonomy = mode;
            let saved = client.upsert_global_goal(g).await?;
            println!(
                "Updated {} autonomy -> {} ({})",
                saved.id,
                saved.autonomy.as_str(),
                saved.title
            );
            Ok(())
        }
        "delete" | "rm" => {
            let goal_id = sub_args
                .first()
                .ok_or("usage: anvil-agentd goals delete <goal-id>")?;
            let msg = client.delete_global_goal(goal_id.clone()).await?;
            println!("{msg}");
            Ok(())
        }
        "sweep" => {
            let force = sub_args.iter().any(|a| a == "--force");
            let val = client
                .trigger_goal_director_sweep(Some("cli_manual_sweep".to_string()), force)
                .await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into())
            );
            Ok(())
        }
        "veto" | "stop" => {
            let dispatch_id = sub_args
                .first()
                .ok_or("usage: anvil-agentd goals veto <dispatch-id> [reason]")?;
            let reason = if sub_args.len() > 1 {
                Some(sub_args[1..].join(" "))
            } else {
                None
            };
            let updated = client
                .veto_goal_dispatch(dispatch_id.clone(), reason)
                .await?;
            println!("Vetoed {} ({})", updated.id, updated.title);
            Ok(())
        }
        "run-now" | "approve" => {
            let dispatch_id = sub_args
                .first()
                .ok_or("usage: anvil-agentd goals run-now <dispatch-id>")?;
            let updated = client.execute_goal_dispatch_now(dispatch_id.clone()).await?;
            println!(
                "Dispatched {} ({}) -> {}",
                updated.id, updated.title, updated.project_id
            );
            Ok(())
        }
        "usage" => {
            let days = sub_args
                .first()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(7);
            let analytics = client.daily_usage_analytics(days).await?;
            println!("Weekly Quota Pace Insights & Low 5h Guardrails (last {}d):", analytics.days);
            for p in &analytics.pace_insights {
                if p.is_short_burst_window() {
                    println!(
                        "  {} [{}] rem={:.1}% | LOW 5h guard — switch to another provider until reset",
                        p.display_name,
                        p.window_label,
                        p.remaining_percent,
                    );
                } else if !p.metered {
                    println!(
                        "  {} [{}] active unmetered external-harness pool",
                        p.display_name, p.window_label,
                    );
                } else {
                    let proj = p
                        .projected_unspent_at_reset_percent
                        .map(|v| format!("proj_unused={v:.1}%"))
                        .unwrap_or_else(|| "proj_unused=n/a".to_string());
                    let ratio_str = p
                        .remaining_to_time_ratio
                        .map(|r| format!("ratio={r:.2}x"))
                        .unwrap_or_else(|| "ratio=n/a".to_string());
                    let daily_str = p
                        .daily_target_percent
                        .map(|d| format!("target={d:.1}%/d"))
                        .unwrap_or_default();
                    println!(
                        "  {} [{}] rem={:.1}% (floor={:.1}%) | {} | urgency={:.0}% ({}) entropy={} | today={:.1}% {} | 7d_avg={:.1}%/d | {}",
                        p.display_name,
                        p.window_label,
                        p.remaining_percent,
                        p.effective_reserve_floor_percent,
                        ratio_str,
                        p.urgency_score * 100.0,
                        p.urgency_band,
                        p.recommended_entropy.as_str(),
                        p.today_burn_percent,
                        daily_str,
                        p.avg_daily_burn_percent_7d,
                        proj
                    );
                    if let Some(req_rate) = p.required_burn_per_hour_percent {
                        let recent_str = p
                            .recent_burn_per_hour_percent
                            .map(|r| format!("{r:.2}%/h"))
                            .unwrap_or_else(|| "n/a".to_string());
                        let vel_str = p
                            .burn_velocity_ratio
                            .map(|v| format!("{v:.2}x"))
                            .unwrap_or_else(|| "n/a".to_string());
                        let land_str = p
                            .projected_remaining_at_landing_percent
                            .map(|v| format!("{v:.1}%"))
                            .unwrap_or_else(|| "n/a".to_string());
                        let runway_str = p
                            .landing_runway_hours
                            .map(|h| format!("{h:.1}h"))
                            .unwrap_or_else(|| "n/a".to_string());
                        let burst_str = p
                            .burst_guard_remaining_percent
                            .map(|b| format!(" | 5h_guard={b:.0}%"))
                            .unwrap_or_default();
                        println!(
                            "    velocity: recent={} vs need={:.2}%/h ({}) -> intensity={} | target={:.0}% runway={} proj_at_landing={}{}",
                            recent_str,
                            req_rate,
                            vel_str,
                            p.recommended_intensity,
                            p.landing_target_percent.unwrap_or(p.effective_reserve_floor_percent),
                            runway_str,
                            land_str,
                            burst_str
                        );
                    }
                }
            }
            if !analytics.model_daily.is_empty() {
                println!("\nDaily Model Usage:");
                for m in analytics.model_daily.iter().take(20) {
                    println!(
                        "  {} | {} | {} | {} | runs={} in={} out={}",
                        m.date,
                        m.provider,
                        m.harness,
                        m.model,
                        m.runs_count,
                        m.input_tokens,
                        m.output_tokens
                    );
                }
            }
            Ok(())
        }
        "shares" | "allocations" => {
            let ov = client.goal_director_overview(7).await?;
            let mut cfg = ov.config.clone();
            let mut changed = false;
            let mut replace_all = false;
            let mut parsed_pairs: Vec<(String, f64)> = Vec::new();
            let mut clear_all = false;
            for arg in sub_args {
                match arg.as_str() {
                    "--equal" | "--clear" | "--reset" => {
                        clear_all = true;
                        changed = true;
                    }
                    "--replace" => {
                        replace_all = true;
                    }
                    other => {
                        if let Some((proj, val)) = other.split_once('=') {
                            let key = proj.trim().to_ascii_lowercase();
                            let pct: f64 = val
                                .trim()
                                .trim_end_matches('%')
                                .parse()
                                .map_err(|_| format!("invalid percentage in `{other}` (expected project=percent, e.g. hazy-trade=40)"))?;
                            if key.is_empty() || !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
                                return Err(format!(
                                    "share percentage must be 0..=100 in `{other}`"
                                ));
                            }
                            parsed_pairs.push((key, pct));
                            changed = true;
                        } else {
                            return Err(format!(
                                "usage: anvil-agentd goals shares [project=pct ...] [--replace] [--equal] (unexpected `{other}`)"
                            ));
                        }
                    }
                }
            }
            let updated_ov = if changed {
                if clear_all || replace_all {
                    cfg.project_quota_shares.clear();
                }
                for (k, v) in parsed_pairs {
                    cfg.project_quota_shares.insert(k, v);
                }
                let _ = client.update_goal_director_config(cfg).await?;
                client.goal_director_overview(7).await?
            } else {
                ov
            };
            println!("Project Priority Shares (soft · never a hard cap):");
            if updated_ov.project_allocations.is_empty() {
                println!("  (no tracked projects yet)");
            } else {
                for a in &updated_ov.project_allocations {
                    let cfg_label = a
                        .configured_share_percent
                        .map(|v| format!("set={v:.1}%"))
                        .unwrap_or_else(|| "auto-equal".to_string());
                    let deficit_sign = if a.deficit_percent >= 0.0 { "+" } else { "" };
                    println!(
                        "  #{} {:<18} target={:5.1}% ({:<10}) | 7d_goal={:5.1}% ({} runs) | 7d_tokens={} | deficit={}{:.1}%",
                        a.priority_rank,
                        a.project_id,
                        a.effective_target_percent,
                        cfg_label,
                        a.actual_goal_share_percent,
                        a.recent_goal_dispatches,
                        a.recent_project_tokens,
                        deficit_sign,
                        a.deficit_percent
                    );
                }
            }
            Ok(())
        }
        "config" => {
            let ov = client.goal_director_overview(7).await?;
            let mut cfg = ov.config;
            let mut changed = false;
            let mut i = 0;
            while i < sub_args.len() {
                match sub_args[i].as_str() {
                    "--enabled" => {
                        i += 1;
                        cfg.enabled = sub_args.get(i).map(|s| s == "true").unwrap_or(true);
                        changed = true;
                    }
                    "--veto-secs" => {
                        i += 1;
                        cfg.veto_window_secs = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --veto-secs")?;
                        changed = true;
                    }
                    "--reserve" => {
                        i += 1;
                        cfg.reserve_floor_percent = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --reserve")?;
                        changed = true;
                    }
                    "--idle-secs" => {
                        i += 1;
                        cfg.idle_grace_secs = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --idle-secs")?;
                        changed = true;
                    }
                    "--eval-secs" => {
                        i += 1;
                        cfg.evaluation_interval_secs = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --eval-secs")?;
                        changed = true;
                    }
                    "--share" => {
                        i += 1;
                        let raw = sub_args
                            .get(i)
                            .ok_or("--share requires project=percent (e.g. hazy-trade=40)")?;
                        let (proj, val) = raw
                            .split_once('=')
                            .ok_or("invalid --share (expected project=percent)")?;
                        let pct: f64 = val
                            .trim()
                            .trim_end_matches('%')
                            .parse()
                            .map_err(|_| "invalid percentage in --share")?;
                        cfg.project_quota_shares
                            .insert(proj.trim().to_ascii_lowercase(), pct.clamp(0.0, 100.0));
                        changed = true;
                    }
                    "--equal-shares" => {
                        cfg.project_quota_shares.clear();
                        changed = true;
                    }
                    "--pacing" => {
                        i += 1;
                        let raw = sub_args.get(i).ok_or("--pacing requires reset_ratio_ramp|steady_daily")?;
                        cfg.pacing_mode = anvil_protocol::QuotaPacingMode::parse_loose(raw)
                            .ok_or("invalid --pacing (expected reset_ratio_ramp or steady_daily)")?;
                        changed = true;
                    }
                    "--cram-hours" => {
                        i += 1;
                        cfg.cram_window_hours = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --cram-hours")?;
                        changed = true;
                    }
                    "--final-reserve" => {
                        i += 1;
                        cfg.final_reserve_floor_percent = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --final-reserve")?;
                        changed = true;
                    }
                    "--landing-hours" => {
                        i += 1;
                        cfg.target_landing_buffer_hours = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --landing-hours")?;
                        changed = true;
                    }
                    "--daily-target" => {
                        i += 1;
                        let raw = sub_args.get(i).ok_or("--daily-target requires percent or auto")?;
                        if raw.eq_ignore_ascii_case("auto") || raw.eq_ignore_ascii_case("none") {
                            cfg.daily_target_percent = None;
                        } else {
                            let pct: f64 = raw
                                .trim()
                                .trim_end_matches('%')
                                .parse()
                                .map_err(|_| "invalid --daily-target")?;
                            cfg.daily_target_percent = Some(pct);
                        }
                        changed = true;
                    }
                    "--entropy-ceiling" => {
                        i += 1;
                        let raw = sub_args.get(i).ok_or("--entropy-ceiling requires focused|balanced|liberal")?;
                        cfg.entropy_ceiling = anvil_protocol::QuotaEntropyPosture::parse_loose(raw)
                            .ok_or("invalid --entropy-ceiling (expected focused|balanced|liberal)")?;
                        changed = true;
                    }
                    "--max-concurrent" => {
                        i += 1;
                        cfg.max_concurrent_goal_runs = sub_args
                            .get(i)
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid --max-concurrent")?;
                        changed = true;
                    }
                    "--allow-busy" => {
                        i += 1;
                        cfg.allow_busy_projects = sub_args.get(i).map(|s| s == "true").unwrap_or(true);
                        changed = true;
                    }
                    "--absorption" => {
                        i += 1;
                        let raw = sub_args
                            .get(i)
                            .ok_or("--absorption requires project=standard|high|unlimited")?;
                        let (proj, tier_raw) = raw
                            .split_once('=')
                            .ok_or("invalid --absorption (expected project=standard|high|unlimited)")?;
                        let tier = anvil_protocol::ProjectQuotaAbsorption::parse_loose(tier_raw)
                            .ok_or("invalid absorption tier (expected standard|high|unlimited)")?;
                        let key = proj.trim().to_ascii_lowercase();
                        let entry = cfg.project_quota_profiles.entry(key).or_default();
                        entry.absorption = tier;
                        changed = true;
                    }
                    "--emphasis" => {
                        i += 1;
                        let raw = sub_args
                            .get(i)
                            .ok_or("--emphasis requires project=guidance text")?;
                        let (proj, text) = raw
                            .split_once('=')
                            .ok_or("invalid --emphasis (expected project=text)")?;
                        let key = proj.trim().to_ascii_lowercase();
                        let entry = cfg.project_quota_profiles.entry(key).or_default();
                        entry.emphasis = text.trim().to_string();
                        changed = true;
                    }
                    _ => {}
                }
                i += 1;
            }
            let out = if changed {
                client.update_goal_director_config(cfg).await?
            } else {
                cfg
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
            );
            Ok(())
        }
        "drain" | "drains" => {
            let action = sub_args.first().map(String::as_str).unwrap_or("list");
            let d_args = if sub_args.len() > 1 {
                &sub_args[1..]
            } else {
                &[]
            };
            match action {
                "list" | "ls" => {
                    let drains = client.list_quota_drains().await?;
                    if drains.is_empty() {
                        println!("No Quota Drain Campaigns configured.");
                    } else {
                        for d in &drains {
                            let rem = match (d.initial_remaining_percent, d.last_remaining_percent) {
                                (Some(a), Some(b)) => format!("{a:.1}%->{b:.1}%"),
                                (_, Some(b)) => format!("{b:.1}% left"),
                                _ => "unmetered".to_string(),
                            };
                            let scope = if d.target_projects.is_empty() {
                                "*".to_string()
                            } else {
                                d.target_projects.join(",")
                            };
                            println!(
                                "{} [{}] {} | mode={} | reset={} | {} | floor={:.1}% | slots={} | dispatches={} | projects={}",
                                d.id,
                                d.status.as_str(),
                                d.provider,
                                d.mode.as_str(),
                                d.reset_at.to_rfc3339(),
                                rem,
                                d.target_floor_percent,
                                d.max_concurrent_runs,
                                d.dispatches_staged,
                                scope,
                            );
                            if !d.focus_directive.is_empty() {
                                println!("   directive: {}", d.focus_directive);
                            }
                            if let Some(ref note) = d.resolution_note {
                                println!("   note: {note}");
                            }
                        }
                    }
                    Ok(())
                }
                "start" | "add" | "ingest" => {
                    let mut req = anvil_protocol::QuotaResetNoticeIngestRequestDto {
                        source: Some(if action == "ingest" {
                            anvil_protocol::QuotaDrainSource::ExternalWatcher
                        } else {
                            anvil_protocol::QuotaDrainSource::OperatorCli
                        }),
                        source_label: Some("cli".to_string()),
                        ..Default::default()
                    };
                    let mut positional = Vec::new();
                    let mut i = 0usize;
                    while i < d_args.len() {
                        match d_args[i].as_str() {
                            "--provider" | "-p" => {
                                i += 1;
                                req.provider = d_args.get(i).cloned();
                            }
                            "--reset-at" | "--reset" | "-r" => {
                                i += 1;
                                req.reset_at = d_args.get(i).cloned();
                            }
                            "--notice" | "--text" => {
                                i += 1;
                                req.notice_text = d_args.get(i).cloned();
                            }
                            "--mode" | "-m" => {
                                i += 1;
                                let raw = d_args.get(i).ok_or("--mode requires priorities|directed")?;
                                req.mode = Some(
                                    anvil_protocol::QuotaDrainMode::parse_loose(raw)
                                        .ok_or("invalid --mode (expected priorities|directed)")?,
                                );
                            }
                            "--title" => {
                                i += 1;
                                req.title = d_args.get(i).cloned();
                            }
                            "--directive" | "--focus" | "-d" => {
                                i += 1;
                                req.focus_directive = d_args.get(i).cloned();
                            }
                            "--projects" => {
                                i += 1;
                                if let Some(raw) = d_args.get(i) {
                                    req.target_projects = raw
                                        .split(',')
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect();
                                }
                            }
                            "--exclude" => {
                                i += 1;
                                if let Some(raw) = d_args.get(i) {
                                    req.excluded_projects = raw
                                        .split(',')
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect();
                                }
                            }
                            "--agents" => {
                                i += 1;
                                if let Some(raw) = d_args.get(i) {
                                    req.target_agent_profiles = raw
                                        .split(',')
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect();
                                }
                            }
                            "--floor" => {
                                i += 1;
                                req.target_floor_percent = d_args.get(i).and_then(|s| s.parse().ok());
                            }
                            "--burst-floor" => {
                                i += 1;
                                req.burst_floor_percent = d_args.get(i).and_then(|s| s.parse().ok());
                            }
                            "--slots" | "--max-concurrent" => {
                                i += 1;
                                req.max_concurrent_runs = d_args.get(i).and_then(|s| s.parse().ok());
                            }
                            "--source" => {
                                i += 1;
                                req.source_label = d_args.get(i).cloned();
                            }
                            "--dedupe-key" => {
                                i += 1;
                                req.dedupe_key = d_args.get(i).cloned();
                            }
                            other if !other.starts_with('-') => positional.push(other.to_string()),
                            _ => {}
                        }
                        i += 1;
                    }
                    if req.notice_text.is_none() && !positional.is_empty() {
                        req.notice_text = Some(positional.join(" "));
                    }
                    let saved = client.ingest_quota_reset_notice(req).await?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into())
                    );
                    Ok(())
                }
                "cancel" | "stop" => {
                    let id = d_args
                        .first()
                        .ok_or("usage: anvil-agentd goals drain cancel <drain_id> [reason]")?
                        .clone();
                    let reason = if d_args.len() > 1 {
                        Some(d_args[1..].join(" "))
                    } else {
                        None
                    };
                    let saved = client.cancel_quota_drain(id, reason).await?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into())
                    );
                    Ok(())
                }
                "delete" | "rm" => {
                    let id = d_args
                        .first()
                        .ok_or("usage: anvil-agentd goals drain delete <drain_id>")?
                        .clone();
                    let msg = client.delete_quota_drain(id).await?;
                    println!("{msg}");
                    Ok(())
                }
                other => Err(format!(
                    "unknown `goals drain` subcommand `{other}` (use list|start|ingest|cancel|delete)"
                )),
            }
        }
        other => Err(format!(
            "unknown goals subcommand `{other}` (use list|add|pause|resume|achieve|delete|sweep|veto|run-now|usage|shares|config|drain)"
        )),
    }
}

async fn cmd_drive(args: Vec<String>) -> Result<(), String> {
    use std::io::Read;

    let Some(sub) = args.first().map(String::as_str) else {
        print_subcommand_help("drive", None);
        return Ok(());
    };
    let rest = &args[1..];
    let socket_path = std::env::var("ANVIL_DRIVER_SOCKET")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or("ANVIL_DRIVER_SOCKET is not set (this command runs inside a Master harness session)")?;
    let token = std::env::var("ANVIL_DRIVER_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or("ANVIL_DRIVER_TOKEN is not set")?;

    let req = match sub {
        "status" => anvil_workers::DriverBridgeRequest::Status,
        "abort" => anvil_workers::DriverBridgeRequest::Abort,
        "diff" => anvil_workers::DriverBridgeRequest::Diff,
        "wait" => {
            let mut timeout_secs: u64 = 120;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--timeout" | "-t" => {
                        i += 1;
                        timeout_secs = rest
                            .get(i)
                            .ok_or("--timeout requires seconds")?
                            .parse::<u64>()
                            .map_err(|e| format!("invalid --timeout: {e}"))?;
                    }
                    other => return Err(format!("unrecognized `drive wait` option '{other}'")),
                }
                i += 1;
            }
            anvil_workers::DriverBridgeRequest::Wait { timeout_secs }
        }
        "read" => {
            let mut tail: usize = 25;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--tail" | "-n" => {
                        i += 1;
                        tail = rest
                            .get(i)
                            .ok_or("--tail requires a count")?
                            .parse::<usize>()
                            .map_err(|e| format!("invalid --tail: {e}"))?;
                    }
                    other => return Err(format!("unrecognized `drive read` option '{other}'")),
                }
                i += 1;
            }
            anvil_workers::DriverBridgeRequest::Read { tail }
        }
        "send" => {
            let mut mode = anvil_workers::DispatchMode::Prompt;
            let mut wait = true;
            let mut timeout_secs: u64 = 120;
            let mut prompt_parts: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--mode" | "-m" => {
                        i += 1;
                        let m = rest.get(i).ok_or("--mode requires a value")?;
                        mode = match m.trim().to_ascii_lowercase().as_str() {
                            "prompt" => anvil_workers::DispatchMode::Prompt,
                            "follow_up" | "followup" | "follow-up" => {
                                anvil_workers::DispatchMode::FollowUp
                            }
                            "steer" => anvil_workers::DispatchMode::Steer,
                            other => {
                                return Err(format!(
                                    "invalid --mode '{other}' (expected prompt, follow_up, or steer)"
                                ));
                            }
                        };
                    }
                    "--wait" => wait = true,
                    "--no-wait" | "--async" => wait = false,
                    "--timeout" | "-t" => {
                        i += 1;
                        timeout_secs = rest
                            .get(i)
                            .ok_or("--timeout requires seconds")?
                            .parse::<u64>()
                            .map_err(|e| format!("invalid --timeout: {e}"))?;
                    }
                    "--stdin" => {
                        let mut buf = String::new();
                        std::io::stdin()
                            .read_to_string(&mut buf)
                            .map_err(|e| format!("failed to read stdin: {e}"))?;
                        prompt_parts.push(buf);
                    }
                    part => prompt_parts.push(part.to_string()),
                }
                i += 1;
            }
            let prompt = prompt_parts.join(" ").trim().to_string();
            if prompt.is_empty() {
                return Err("`drive send` requires a non-empty prompt".into());
            }
            anvil_workers::DriverBridgeRequest::Send {
                prompt,
                mode,
                wait,
                timeout_secs,
            }
        }
        "answer" => {
            let request_id = rest
                .first()
                .ok_or("usage: anvil-agentd drive answer <request_id> --question <qid> --choice <answer> [--wait] | --cancel")?
                .clone();
            let mut answers_map: std::collections::BTreeMap<String, Vec<String>> =
                std::collections::BTreeMap::new();
            let mut current_q: Option<String> = None;
            let mut raw_json: Option<String> = None;
            let mut cancel = false;
            let mut reason: Option<String> = None;
            let mut wait = false;
            let mut timeout_secs: u64 = 120;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--question" | "-q" => {
                        i += 1;
                        let q = rest.get(i).ok_or("--question requires a question_id")?.clone();
                        answers_map.entry(q.clone()).or_default();
                        current_q = Some(q);
                    }
                    "--choice" | "--answer" | "-a" => {
                        i += 1;
                        let val = rest.get(i).ok_or("--choice requires a value")?.clone();
                        let qid = current_q.clone().unwrap_or_else(|| "q1".to_string());
                        answers_map.entry(qid).or_default().push(val);
                    }
                    "--json" => {
                        i += 1;
                        raw_json = Some(rest.get(i).ok_or("--json requires a JSON array")?.clone());
                    }
                    "--cancel" => cancel = true,
                    "--reason" => {
                        i += 1;
                        reason = Some(rest.get(i).ok_or("--reason requires text")?.clone());
                    }
                    "--wait" => wait = true,
                    "--timeout" | "-t" => {
                        i += 1;
                        timeout_secs = rest
                            .get(i)
                            .ok_or("--timeout requires seconds")?
                            .parse::<u64>()
                            .map_err(|e| format!("invalid --timeout: {e}"))?;
                    }
                    other => return Err(format!("unrecognized `drive answer` option '{other}'")),
                }
                i += 1;
            }
            let answers = if let Some(j) = raw_json {
                serde_json::from_str::<Vec<anvil_workers::BuilderQuestionAnswer>>(&j)
                    .map_err(|e| format!("invalid --json answers payload: {e}"))?
            } else {
                answers_map
                    .into_iter()
                    .map(|(question_id, answers)| anvil_workers::BuilderQuestionAnswer {
                        question_id,
                        answers,
                    })
                    .collect()
            };
            anvil_workers::DriverBridgeRequest::Answer {
                request_id,
                answers,
                cancel,
                reason,
                wait,
                timeout_secs,
            }
        }
        other => {
            return Err(format!(
                "unknown `drive` subcommand '{other}' (expected status|send|wait|read|answer|abort|diff)"
            ));
        }
    };

    let resp = anvil_workers::send_driver_bridge_request(&socket_path, &token, req)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{}".into())
    );
    if !resp.ok {
        return Err(resp
            .error
            .unwrap_or_else(|| format!("drive operation failed ({})", resp.outcome)));
    }
    Ok(())
}

async fn cmd_internal_update_watchdog(args: Vec<String>) -> Result<(), String> {
    let mut pid: Option<u32> = None;
    let mut state_file: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut timeout_secs: u64 = 25;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pid" => {
                i += 1;
                pid = Some(
                    args.get(i)
                        .ok_or("--pid requires a value")?
                        .parse::<u32>()
                        .map_err(|e| format!("invalid --pid: {e}"))?,
                );
            }
            "--state-file" => {
                i += 1;
                state_file = Some(PathBuf::from(
                    args.get(i).ok_or("--state-file requires a value")?,
                ));
            }
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--data-dir requires a value")?,
                ));
            }
            "--timeout" => {
                i += 1;
                timeout_secs = args
                    .get(i)
                    .ok_or("--timeout requires a value")?
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --timeout: {e}"))?;
            }
            _ => {}
        }
        i += 1;
    }
    let pid = pid.ok_or("internal-update-watchdog requires --pid")?;
    let state_file = state_file.ok_or("internal-update-watchdog requires --state-file")?;
    crate::peer_update::run_internal_update_watchdog(pid, state_file, data_dir, timeout_secs).await
}

async fn cmd_update(args: Vec<String>) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let sub_args = if args.is_empty() {
        &[][..]
    } else {
        &args[1..]
    };

    if sub == "stage" {
        let mut src_bin: Option<PathBuf> = None;
        let mut target: Option<String> = None;
        let mut data_dir: Option<PathBuf> = None;
        let mut version: Option<String> = None;
        let mut git_sha: Option<String> = None;
        let mut i = 0;
        while i < sub_args.len() {
            match sub_args[i].as_str() {
                "--target" => {
                    i += 1;
                    target = Some(sub_args.get(i).ok_or("--target requires a value")?.clone());
                }
                "--data-dir" => {
                    i += 1;
                    data_dir = Some(PathBuf::from(
                        sub_args.get(i).ok_or("--data-dir requires a value")?,
                    ));
                }
                "--version" => {
                    i += 1;
                    version = Some(sub_args.get(i).ok_or("--version requires a value")?.clone());
                }
                "--git-sha" => {
                    i += 1;
                    git_sha = Some(sub_args.get(i).ok_or("--git-sha requires a value")?.clone());
                }
                val if !val.starts_with('-') && src_bin.is_none() => {
                    src_bin = Some(PathBuf::from(val));
                }
                other => return Err(format!("unrecognized `update stage` option '{other}'")),
            }
            i += 1;
        }
        let src_bin = src_bin.ok_or("usage: anvil-agentd update stage <BINARY_PATH> --target <TRIPLE>")?;
        let target = target.unwrap_or_else(|| crate::peer_update::BUILD_TARGET_TRIPLE.to_string());
        let dd = data_dir.unwrap_or_else(default_data_dir);
        let (sha256, size_bytes) = crate::peer_update::hash_file_sha256(&src_bin)?;
        let target_dir = dd.join("staged-releases").join(&target);
        std::fs::create_dir_all(&target_dir)
            .map_err(|e| format!("create {}: {e}", target_dir.display()))?;
        let dst = target_dir.join("anvil-agentd");
        let tmp = target_dir.join(format!("anvil-agentd.tmp.{}", std::process::id()));
        std::fs::copy(&src_bin, &tmp).map_err(|e| format!("copy staged binary: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
        }
        std::fs::rename(&tmp, &dst).map_err(|e| format!("install staged binary: {e}"))?;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let meta = crate::peer_update::StagedReleaseMetadataFile {
            version: version.unwrap_or_else(|| crate::peer_update::BUILD_VERSION.to_string()),
            git_sha: git_sha.unwrap_or_else(|| crate::peer_update::BUILD_GIT_SHA.to_string()),
            git_dirty: false,
            built_at_epoch_secs: now_secs,
            binary_sha256: Some(sha256.clone()),
        };
        std::fs::write(
            target_dir.join("release.json"),
            serde_json::to_vec_pretty(&meta).unwrap_or_default(),
        )
        .map_err(|e| format!("write release.json: {e}"))?;
        println!(
            "staged {} ({} bytes, sha256={}) for target {} in {}",
            src_bin.display(),
            size_bytes,
            &sha256[..sha256.len().min(12)],
            target,
            dst.display()
        );
        return Ok(());
    }

    let (client, rest) = build_client_from_args(sub_args)?;
    match sub {
        "status" => {
            let as_json = rest.iter().any(|a| a == "--json");
            let status = client.cluster_update_status().await?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status).unwrap_or_else(|_| "{}".into())
                );
                return Ok(());
            }
            println!(
                "Leader:      {} ({})  {}",
                status.leader_label,
                status.leader_id,
                status.leader_build.short_label()
            );
            println!(
                "Auto-update: {} (drain={}s, verify={}s, max_concurrent={}, cooldown={}s)",
                if status.policy.auto_update_enabled {
                    "ON (drain-safe rolling)"
                } else {
                    "OFF"
                },
                status.policy.drain_timeout_secs,
                status.policy.health_verify_timeout_secs,
                status.policy.max_concurrent_peers,
                status.policy.cooldown_after_failure_secs
            );
            println!("Staged:      {} target(s)", status.staged_releases.len());
            for rel in &status.staged_releases {
                println!(
                    "  - {:26} {}  ({:.1} MiB, source={})",
                    rel.target_triple,
                    rel.short_label(),
                    rel.size_bytes as f64 / (1024.0 * 1024.0),
                    rel.source
                );
            }
            if status.peers.is_empty() {
                println!("Peers:       (none)");
            } else {
                println!(
                    "Peers:       {} total, {} outdated",
                    status.peers.len(),
                    status.outdated_peer_count
                );
                for p in &status.peers {
                    let build_str = p
                        .current_build
                        .as_ref()
                        .map(|b| b.short_label())
                        .unwrap_or_else(|| "(pre-update binary)".to_string());
                    let state_str = p
                        .update_status
                        .as_ref()
                        .map(|s| {
                            if s.draining_for_update {
                                format!("draining(builders={})", s.active_builders)
                            } else {
                                s.state.as_str().to_string()
                            }
                        })
                        .unwrap_or_else(|| "unknown".to_string());
                    let tag = if !p.online {
                        "OFFLINE"
                    } else if p.up_to_date {
                        "UP-TO-DATE"
                    } else if p.update_available {
                        "UPDATE-AVAIL"
                    } else if p.staged_release.is_some() {
                        "NEWER-BUILD"
                    } else {
                        "NO-ARTIFACT"
                    };
                    let rb = if p.update_status.as_ref().is_some_and(|s| s.can_rollback) {
                        " [.prev ready]"
                    } else {
                        ""
                    };
                    println!(
                        "  - {:14} [{:12}] {:28} state={:<14}{}",
                        p.label, tag, build_str, state_str, rb
                    );
                    if let Some(ref res) = p.last_result {
                        println!("      last: {res}");
                    }
                }
            }
            Ok(())
        }
        "rollout" | "apply" => {
            let mut node_id: Option<String> = None;
            let mut force = false;
            let mut allow_downgrade = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--node" => {
                        i += 1;
                        node_id = Some(rest.get(i).ok_or("--node requires a value")?.clone());
                    }
                    "--force" => force = true,
                    "--allow-downgrade" => allow_downgrade = true,
                    other => return Err(format!("unrecognized `update rollout` option '{other}'")),
                }
                i += 1;
            }
            let res = client
                .trigger_cluster_update_rollout(anvil_protocol::ClusterUpdateRolloutRequest {
                    node_id,
                    force,
                    allow_downgrade,
                })
                .await?;
            println!("{}", res.message);
            for s in &res.skipped {
                println!("  skipped: {s}");
            }
            Ok(())
        }
        "rollback" => {
            let mut node_id: Option<String> = None;
            let mut force = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--node" => {
                        i += 1;
                        node_id = Some(rest.get(i).ok_or("--node requires a value")?.clone());
                    }
                    "--force" => force = true,
                    val if !val.starts_with('-') && node_id.is_none() => {
                        node_id = Some(val.to_string());
                    }
                    other => return Err(format!("unrecognized `update rollback` option '{other}'")),
                }
                i += 1;
            }
            let node_id = node_id
                .ok_or("usage: anvil-agentd update rollback --node <HOST_OR_NODE_ID> [--force]")?;
            let res = client
                .rollback_peer_update(anvil_protocol::ClusterUpdateRollbackRequest {
                    node_id,
                    force,
                })
                .await?;
            println!("rollback [{}]: {} ({})", res.node_id, res.status, res.detail);
            Ok(())
        }
        "policy" => {
            let mut patch = anvil_protocol::ClusterUpdatePolicyPatch::default();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--auto" => {
                        i += 1;
                        let v = rest.get(i).ok_or("--auto requires on|off")?.to_ascii_lowercase();
                        patch.auto_update_enabled = match v.as_str() {
                            "on" | "true" | "1" | "yes" => Some(true),
                            "off" | "false" | "0" | "no" => Some(false),
                            _ => return Err(format!("invalid --auto '{v}' (use on|off)")),
                        };
                    }
                    "--drain-timeout" => {
                        i += 1;
                        patch.drain_timeout_secs = Some(
                            rest.get(i)
                                .ok_or("--drain-timeout requires seconds")?
                                .parse::<u64>()
                                .map_err(|e| format!("invalid --drain-timeout: {e}"))?,
                        );
                    }
                    "--verify-timeout" => {
                        i += 1;
                        patch.health_verify_timeout_secs = Some(
                            rest.get(i)
                                .ok_or("--verify-timeout requires seconds")?
                                .parse::<u64>()
                                .map_err(|e| format!("invalid --verify-timeout: {e}"))?,
                        );
                    }
                    "--cooldown" => {
                        i += 1;
                        patch.cooldown_after_failure_secs = Some(
                            rest.get(i)
                                .ok_or("--cooldown requires seconds")?
                                .parse::<u64>()
                                .map_err(|e| format!("invalid --cooldown: {e}"))?,
                        );
                    }
                    "--allow-downgrade" => {
                        i += 1;
                        let v = rest
                            .get(i)
                            .ok_or("--allow-downgrade requires on|off")?
                            .to_ascii_lowercase();
                        patch.allow_downgrade = match v.as_str() {
                            "on" | "true" | "1" => Some(true),
                            "off" | "false" | "0" => Some(false),
                            _ => return Err(format!("invalid --allow-downgrade '{v}' (use on|off)")),
                        };
                    }
                    other => return Err(format!("unrecognized `update policy` option '{other}'")),
                }
                i += 1;
            }
            let saved = client.update_cluster_update_policy(patch).await?;
            println!(
                "update policy saved: auto={} drain={}s verify={}s max_concurrent={} cooldown={}s allow_downgrade={}",
                saved.auto_update_enabled,
                saved.drain_timeout_secs,
                saved.health_verify_timeout_secs,
                saved.max_concurrent_peers,
                saved.cooldown_after_failure_secs,
                saved.allow_downgrade
            );
            Ok(())
        }
        other => Err(format!(
            "unknown `update` subcommand '{other}' (expected status|rollout|rollback|policy|stage)"
        )),
    }
}

async fn cmd_migrate_to_postgres(args: Vec<String>) -> Result<(), String> {
    let mut data_dir = default_data_dir();
    let mut database_url = std::env::var("ANVIL_DATABASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut truncate_first = false;
    let mut batch_size = 500usize;
    let mut allow_live = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                let v = args.get(i).ok_or("--data-dir requires a value")?;
                data_dir = PathBuf::from(v);
            }
            "--database-url" => {
                i += 1;
                let v = args.get(i).ok_or("--database-url requires a value")?;
                database_url = Some(v.trim().to_string());
            }
            "--truncate" => {
                truncate_first = true;
            }
            "--batch-size" => {
                i += 1;
                let v = args.get(i).ok_or("--batch-size requires a value")?;
                batch_size = v
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --batch-size '{v}': {e}"))?;
            }
            "--allow-live" => {
                allow_live = true;
            }
            other => {
                return Err(format!(
                    "unrecognized `migrate-to-postgres` option '{other}'. Run `anvil-agentd migrate-to-postgres --help`."
                ));
            }
        }
        i += 1;
    }

    let database_url = database_url.ok_or_else(|| {
        "missing PostgreSQL target URL: pass --database-url postgres://... or set ANVIL_DATABASE_URL"
            .to_string()
    })?;

    let report = crate::pg_migrate::run_sqlite_to_postgres_migration(
        crate::pg_migrate::MigrateToPostgresOptions {
            data_dir: data_dir.clone(),
            database_url,
            truncate_first,
            batch_size,
            allow_live,
        },
    )
    .await?;

    println!(
        "\nMigration verified across all {} tables: sqlite_total={} rows, postgres_total={} rows.",
        report.tables.len(),
        report.total_sqlite_rows,
        report.total_postgres_rows
    );
    println!(
        "Original SQLite files under {} were left untouched as read-only backups.",
        data_dir.display()
    );
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pause_and_resume_cli_flags() {
        let p1 = parse_pause_cli_args(
            &[
                "--reason".to_string(),
                "cooling laptop".to_string(),
                "--no-abort".to_string(),
                "--json".to_string(),
            ],
            true,
        )
        .expect("pause-all args should parse");
        assert_eq!(
            p1,
            PauseCliArgs {
                status_only: false,
                reason: Some("cooling laptop".to_string()),
                abort_active: false,
                json: true,
            }
        );

        let p2 = parse_pause_cli_args(&["--status".to_string()], false)
            .expect("pause --status should parse");
        assert!(p2.status_only);

        let p3 = parse_pause_cli_args(&["--all".to_string()], false)
            .expect("pause --all should parse");
        assert!(!p3.status_only);
        assert!(p3.abort_active);

        assert!(
            parse_pause_cli_args(&[], false).is_err(),
            "bare `pause` without --all or --status must error"
        );
        assert!(
            parse_resume_cli_args(&[], false).is_err(),
            "bare `resume` without --all must error"
        );
        assert_eq!(
            parse_resume_cli_args(&["--all".to_string(), "--json".to_string()], false).unwrap(),
            true
        );
        assert_eq!(parse_resume_cli_args(&[], true).unwrap(), false);
    }
}

//! Managed `anvil-agentd` server lifecycle (HTTP/WS + UDS + Peer Mesh + PID file).

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use std::sync::Arc;
use anvil_runtime::{AnvilRuntime, AnvilRuntimeOverrides, PeerOpsPort, build_mesh_adapter};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::{DEFAULT_HTTP_PORT, DaemonConfig};
use crate::http::{HttpState, build_http_router};
use crate::peer_mesh::PeerMeshManager;
use crate::peer_update::PeerUpdateManager;
use crate::uds::spawn_uds_server;

pub struct DaemonServer;

/// Handle to a running `anvil-agentd` instance (used by `main.rs` and multi-node integration tests).
pub struct RunningDaemon {
    pub runtime: AnvilRuntime,
    pub mesh: PeerMeshManager,
    pub http_addr: Option<SocketAddr>,
    pub advertise_addr: Option<String>,
    pub socket_path: Option<PathBuf>,
    pid_file: Option<PathBuf>,
    http_shutdown_tx: Option<oneshot::Sender<()>>,
    http_task: Option<JoinHandle<()>>,
    tasks: Vec<JoinHandle<()>>,
}

impl DaemonServer {
    pub async fn start(config: DaemonConfig) -> Result<RunningDaemon, String> {
        Self::start_with_overrides(config, AnvilRuntimeOverrides::default()).await
    }

    pub async fn start_with_overrides(
        config: DaemonConfig,
        overrides: AnvilRuntimeOverrides,
    ) -> Result<RunningDaemon, String> {
        Box::pin(Self::start_with_overrides_inner(config, overrides)).await
    }

    async fn start_with_overrides_inner(
        config: DaemonConfig,
        overrides: AnvilRuntimeOverrides,
    ) -> Result<RunningDaemon, String> {
        let has_cluster_token = config
            .cluster_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

        // C1: Fail closed at startup when multi-node / peer / mesh options are configured without
        // `ANVIL_CLUSTER_TOKEN` — `/v1/peer/*` never accepts unauthenticated peer traffic.
        if !has_cluster_token && (!config.peers.is_empty() || config.bind_mesh_ip || config.worker_only) {
            return Err(
                "ANVIL_CLUSTER_TOKEN (--cluster-token) is required when configuring peers, --worker-only, or --bind-mesh-ip; refusing to start with unauthenticated peer mesh"
                    .to_string(),
            );
        }

        // Bind HTTP listener FIRST so ephemeral port `:0` resolves before advertising to peers!
        let mut desired_bind = config.http_bind;
        if config.bind_mesh_ip {
            let probe = build_mesh_adapter(
                config.mesh_provider,
                None,
                config.peers.clone(),
                config.mesh_tag_or_group.clone(),
            );
            let self_ep = probe.inspect_self().await;
            if let Some(ip_str) = self_ep.ip
                && let Ok(ip) = ip_str.parse::<IpAddr>()
            {
                let port = desired_bind
                    .map(|a| a.port())
                    .unwrap_or(DEFAULT_HTTP_PORT);
                desired_bind = Some(SocketAddr::new(ip, port));
            }
        }

        if !has_cluster_token
            && let Some(addr) = desired_bind
            && !anvil_protocol::is_loopback_ip(addr.ip())
        {
            tracing::warn!(
                bind = %addr,
                "starting anvil-agentd on non-loopback address without ANVIL_CLUSTER_TOKEN; all /v1/peer/* endpoints will reject requests (401 Unauthorized) until ANVIL_CLUSTER_TOKEN is configured"
            );
        }

        let (listener, bound_http_addr) = match desired_bind {
            Some(addr) => {
                let l = TcpListener::bind(addr)
                    .await
                    .map_err(|e| format!("bind HTTP listener on {addr}: {e}"))?;
                let local = l
                    .local_addr()
                    .map_err(|e| format!("read bound local_addr: {e}"))?;
                (Some(l), Some(local))
            }
            None => (None, None),
        };

        let resolved_advertise = config.advertise_addr.clone().or_else(|| {
            bound_http_addr.map(|a| {
                let ip = if a.ip().is_unspecified() {
                    IpAddr::from([127, 0, 0, 1])
                } else {
                    a.ip()
                };
                format!("http://{ip}:{}", a.port())
            })
        });

        let runtime_cfg = config.to_runtime_config(resolved_advertise.clone());
        let runtime = Box::pin(AnvilRuntime::start_with_overrides(runtime_cfg, overrides))
            .await
            .map_err(|e| format!("start anvil-runtime: {e}"))?;

        let local_health_url = bound_http_addr.map(|a| {
            let ip = if a.ip().is_unspecified() {
                IpAddr::from([127, 0, 0, 1])
            } else {
                a.ip()
            };
            format!("http://{ip}:{}/v1/health", a.port())
        });
        let updater = PeerUpdateManager::new_with_overrides(
            runtime.clone(),
            config.cluster_token.clone(),
            config.data_dir.clone(),
            local_health_url,
            config.disable_self_update,
            config.update_overrides.clone().unwrap_or_default(),
        );

        let mesh = PeerMeshManager::new(
            runtime.clone(),
            updater.clone(),
            config.cluster_token.clone(),
            config.heartbeat_interval,
            config.election_timeout,
            config.replication_interval,
            config.mesh_discovery_interval,
        );
        runtime.attach_peer_ops(Arc::new(mesh.clone()) as Arc<dyn PeerOpsPort>);
        runtime
            .workers()
            .attach_workspace_replicator(Arc::new(mesh.clone()))
            .await;
        runtime
            .register_self_build_info(crate::peer_update::current_node_build_info())
            .await;

        let mut tasks = mesh.spawn_background_loops();

        // Start Unix Domain Socket listener if configured.
        let socket_path = config.socket_path.clone();
        if let Some(ref sock) = socket_path {
            match spawn_uds_server(sock.clone(), mesh.clone()) {
                Ok(handle) => tasks.push(handle),
                Err(e) => {
                    for h in tasks.drain(..) {
                        h.abort();
                    }
                    mesh.shutdown_remote_relays().await;
                    runtime.shutdown().await;
                    return Err(format!("bind UDS {}: {e}", sock.display()));
                }
            }
        }

        // Start Axum HTTP/WS listener if configured.
        let mut http_shutdown_tx = None;
        let mut http_task = None;
        if let Some(tcp_listener) = listener {
            let state = HttpState {
                mesh: mesh.clone(),
                admin_token: config.admin_token.clone(),
                auth_mode: config.auth_mode,
                allow_unauthenticated_loopback: config.allow_unauthenticated_loopback,
                pair_failures: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                artifact_stream_tokens: Arc::new(tokio::sync::RwLock::new(
                    std::collections::HashMap::new(),
                )),
            };
            let app = build_http_router(state);
            let (tx, rx) = oneshot::channel::<()>();
            http_shutdown_tx = Some(tx);
            http_task = Some(tokio::spawn(async move {
                let _ = axum::serve(
                    tcp_listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
            }));
        }

        // Write PID file when durable data_dir is configured.
        let pid_file = config.pid_file_path();
        if let Some(ref pid_path) = pid_file {
            if let Some(parent) = pid_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(pid_path, format!("{}\n", std::process::id()));
        }

        // C8: Seed persisted peer endpoints and run deferred remote-owner lease reconciliation
        // AFTER PeerMeshManager + peer_ops + HTTP bind are live so surviving `--worker-only` peers
        // (`archlinux`, etc.) announce or respond to probes before any remote lease is released.
        mesh.seed_persisted_peer_endpoints().await;
        if let Some(handle) =
            mesh.spawn_startup_remote_lease_reconciliation(config.remote_lease_startup_grace)
        {
            tasks.push(handle);
        }

        // Mark any in-flight self-update verified now that HTTP/UDS/runtime started cleanly!
        updater.mark_verified_on_boot();

        // C8: Verify any pending self-update receipt strictly AFTER UDS/HTTP bind and once
        // leadership is writable (single-node leader verifies immediately here; multi-node leaders
        // also verify inside `run_post_takeover_recovery` / `notify_leadership_changed_with_options`
        // once election completes).
        runtime.maybe_verify_pending_self_update().await;

        Ok(RunningDaemon {
            runtime,
            mesh,
            http_addr: bound_http_addr,
            advertise_addr: resolved_advertise,
            socket_path,
            pid_file,
            http_shutdown_tx,
            http_task,
            tasks,
        })
    }
}

impl RunningDaemon {
    pub fn http_url(&self) -> Option<String> {
        self.http_addr.map(|a| format!("http://{a}"))
    }

    /// Gracefully stop HTTP/WS, UDS, peer mesh loops, and the underlying `AnvilRuntime`.
    ///
    /// Order matters for multi-node consistency:
    /// 1. Mark leadership as draining so no new client mutations or elections start.
    /// 2. Stop local builders/specialists and runtime loops while HTTP + peer mesh are STILL UP,
    ///    so any final teardown events commit cleanly.
    /// 3. Give online voting followers a bounded window (up to 3s) to replicate those final events.
    /// 4. Close HTTP/WS, abort server loops, close remote relays, and truncate SQLite WALs.
    pub async fn shutdown(mut self) {
        self.runtime.leadership().set_draining_shutdown(true);
        self.runtime.shutdown().await;
        self.mesh
            .flush_followers_before_shutdown(std::time::Duration::from_secs(3))
            .await;

        if let Some(tx) = self.http_shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mut http_task) = self.http_task.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(2), &mut http_task)
                .await
                .is_err()
            {
                http_task.abort();
            }
        }
        for h in self.tasks.drain(..) {
            h.abort();
        }
        self.mesh.shutdown_remote_relays().await;
        self.runtime.checkpoint_wal_for_shutdown().await;
        if let Some(sock) = self.socket_path.take() {
            let _ = std::fs::remove_file(sock);
        }
        if let Some(pid) = self.pid_file.take() {
            let _ = std::fs::remove_file(pid);
        }
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        if let Some(tx) = self.http_shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(http_task) = self.http_task.take() {
            http_task.abort();
        }
        for h in self.tasks.drain(..) {
            h.abort();
        }
        if let Some(sock) = self.socket_path.take() {
            let _ = std::fs::remove_file(sock);
        }
        if let Some(pid) = self.pid_file.take() {
            let _ = std::fs::remove_file(pid);
        }
    }
}

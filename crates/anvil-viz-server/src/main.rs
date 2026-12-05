use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anvil_viz_server::bridge::{BurstConfigDto, LiveBridge};
use anvil_viz_server::daemon_attach::DaemonAttachConfig;
use anvil_viz_server::routes::build_router;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("ANVIL_VIZ_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4177);
    let data_dir: Option<PathBuf> = std::env::var("ANVIL_VIZ_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    let mut burst_cfg = BurstConfigDto::default();
    if let Ok(raw) = std::env::var("ANVIL_CHECKPOINT_INTERVAL_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        burst_cfg.checkpoint_interval_secs = secs;
    }

    let (bridge, attached_desc) = if let Some(attach) = DaemonAttachConfig::from_env() {
        let desc = attach.describe();
        let b = LiveBridge::start_attached(attach.into_client(), burst_cfg)
            .await
            .expect("attach anvil-viz-server to anvil-agentd");
        (b, Some(desc))
    } else {
        let b = LiveBridge::start(data_dir.clone(), burst_cfg)
            .await
            .expect("start anvil-viz-server live bridge");
        (b, None)
    };
    let llm = bridge.llm_status().clone();
    let app = build_router(bridge);

    let host: IpAddr = std::env::var("ANVIL_VIZ_HOST")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let addr = SocketAddr::new(host, port);
    if let Some(target) = attached_desc {
        println!(
            "anvil-viz-server listening on http://{addr} (ws://{addr}/ws) [attached to anvil-agentd at {target} | llm={} model={} configured={}]",
            llm.provider, llm.model, llm.configured
        );
    } else {
        println!(
            "anvil-viz-server listening on http://{addr} (ws://{addr}/ws) [standalone | llm={} model={} configured={}]",
            llm.provider, llm.model, llm.configured
        );
    }
    if let Some(err) = &llm.error {
        eprintln!("WARNING: {err}");
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind TCP listener");
    axum::serve(listener, app).await.expect("serve axum");
}

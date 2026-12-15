use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anvil_viz_server::bridge::{BurstConfigDto, LiveBridge};
use anvil_viz_server::daemon_attach::DaemonAttachConfig;
use anvil_viz_server::routes::build_router_with_static_dir;

fn resolve_static_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("ANVIL_VIZ_STATIC_DIR") {
        let p = PathBuf::from(raw.trim());
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    let cwd_candidate = PathBuf::from("apps/excalidraw-bridge/dist");
    if cwd_candidate.join("index.html").is_file() {
        return Some(cwd_candidate);
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            let cand = anc.join("apps/excalidraw-bridge/dist");
            if cand.join("index.html").is_file() {
                return Some(cand);
            }
        }
    }
    None
}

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
        let b = LiveBridge::start_attached_with_data_dir(
            attach.into_client(),
            burst_cfg,
            data_dir.clone(),
        )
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
    let static_dir = resolve_static_dir();
    let app = build_router_with_static_dir(bridge, static_dir.clone());

    let host: IpAddr = std::env::var("ANVIL_VIZ_HOST")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let addr = SocketAddr::new(host, port);
    let ui_note = match &static_dir {
        Some(dir) => format!(" | ui=http://{addr}/live (dist={})", dir.display()),
        None => String::new(),
    };
    if let Some(target) = attached_desc {
        println!(
            "anvil-viz-server listening on http://{addr} (ws://{addr}/ws){ui_note} [attached to anvil-agentd at {target} | llm={} model={} configured={}]",
            llm.provider, llm.model, llm.configured
        );
    } else {
        println!(
            "anvil-viz-server listening on http://{addr} (ws://{addr}/ws){ui_note} [standalone | llm={} model={} configured={}]",
            llm.provider, llm.model, llm.configured
        );
    }
    if let Some(err) = &llm.error {
        eprintln!("WARNING: {err}");
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind TCP listener");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("serve axum");
}

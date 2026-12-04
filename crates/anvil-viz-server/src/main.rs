mod bridge;
mod fs_tree;
mod routes;

use std::net::SocketAddr;
use std::path::PathBuf;

use bridge::{BurstConfigDto, LiveBridge};
use routes::build_router;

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

    let bridge = LiveBridge::start(data_dir.clone(), BurstConfigDto::default())
        .await
        .expect("start anvil-viz-server live bridge");
    let llm = bridge.llm_status().clone();
    let app = build_router(bridge);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    println!(
        "anvil-viz-server listening on http://{addr} (ws://{addr}/ws) [llm={} model={} configured={}]",
        llm.provider, llm.model, llm.configured
    );
    if let Some(err) = &llm.error {
        eprintln!("WARNING: {err}");
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind TCP listener");
    axum::serve(listener, app).await.expect("serve axum");
}

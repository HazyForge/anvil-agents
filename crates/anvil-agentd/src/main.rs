#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Err(err) = anvil_agentd::cli::run_cli(args).await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

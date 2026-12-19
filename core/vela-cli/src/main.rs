#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = vela_cli::cli::run_cli(args).await;
    std::process::exit(code);
}

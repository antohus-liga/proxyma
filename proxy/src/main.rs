use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match proxyma_proxy::app::run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("proxyma-proxy: {error}");
            ExitCode::FAILURE
        }
    }
}

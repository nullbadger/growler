use anyhow::Context;
use growler_example::Server;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let bind = std::env::var("GROWLER_BIND")
        .unwrap_or_else(|_| "127.0.0.1:7878".into())
        .parse()
        .context("GROWLER_BIND must be a socket address")?;
    let api_key = std::env::var("GROWLER_API_KEY").unwrap_or_else(|_| "example".into());
    Server::serve(bind, api_key).await
}

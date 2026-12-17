mod bridge;
mod job;
mod wire;
mod worker;

use anyhow::{Context, Result, bail};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    let Some(addr) = args.next() else {
        bail!("usage: jrt serve HOST:PORT [MAX_JOBS]  (requires JRT_KEY, optional JRT_FFMPEG)");
    };
    let key = hex::decode(std::env::var("JRT_KEY").context("missing JRT_KEY")?)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected a 32-byte hex key"))?;
    match mode.as_str() {
        "serve" => worker::listen(addr, key, args.next().as_deref().unwrap_or("4").parse()?).await,
        "bridge" | "predict" => bridge::run(addr, key, mode == "predict", args.collect()).await,
        _ => bail!("unknown mode"),
    }
}

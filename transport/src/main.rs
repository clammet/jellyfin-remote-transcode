mod ass;
mod bridge;
mod cache;
mod job;
mod status;
mod wire;
mod worker;

use anyhow::{Context, Result, bail};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let mode = args.next().unwrap_or_default();
    let Some(addr) = args.next() else {
        bail!("usage: jrt serve HOST:PORT [MAX_JOBS]  (requires JRT_KEY, optional JRT_FFMPEG)");
    };
    if mode == "prune" {
        let gib = args.next().context("missing cache size")?.parse()?;
        let minutes = args.next().context("missing cache retention")?.parse()?;
        anyhow::ensure!(gib > 0 && minutes > 0, "invalid cache limits");
        return cache::Cache::prune(&addr, gib, minutes);
    }
    let managed = mode == "managed";
    let secret = if managed {
        // The app holds this private pipe open for the worker's lifetime.
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line.trim_end().to_owned()
    } else if matches!(mode.as_str(), "bridge" | "predict" | "strip-ass")
        && args.next_if(|arg| arg == "--key-file").is_some()
    {
        let path = args.next().context("missing key file path")?;
        std::fs::read_to_string(path).context("cannot read JRT key file")?
    } else {
        std::env::var("JRT_KEY").context("missing JRT_KEY")?
    };
    let key = hex::decode(secret)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected a 32-byte hex key"))?;
    match mode.as_str() {
        "serve" | "managed" => {
            let limit = args.next().as_deref().unwrap_or("4").parse()?;
            let result = worker::listen(addr, key, limit, managed).await;
            if managed && let Err(error) = &result {
                println!("{}", serde_json::json!({ "error": format!("{error:#}") }));
            }
            result
        }
        "bridge" | "predict" => bridge::run(addr, key, mode == "predict", args.collect()).await,
        "strip-ass" => ass::bridge(addr, key).await,
        _ => bail!("unknown mode"),
    }
}

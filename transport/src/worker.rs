use crate::{
    job::{Job, Request},
    status::{self, Activity},
    wire::*,
};
use anyhow::{Context, Result, bail, ensure};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::{Semaphore, oneshot, watch},
    time::{interval, timeout},
};

type Connection = (Tx, Rx);
type Claims = Mutex<HashMap<Job, oneshot::Sender<Connection>>>;
struct Worker {
    jobs: Semaphore,
    predictions: Semaphore,
    claims: Claims,
    status: Option<status::Jobs>,
}

fn ffmpeg() -> std::ffi::OsString {
    std::env::var_os("JRT_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

pub async fn listen(addr: String, key: [u8; 32], limit: usize, managed: bool) -> Result<()> {
    ensure!((1..=256).contains(&limit), "expected 1-256 slots");
    let version = Command::new(ffmpeg())
        .env_remove("JRT_KEY")
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .context("checking FFmpeg, set JRT_FFMPEG to its executable")?;
    ensure!(version.success(), "FFmpeg failed its startup check");
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("could not listen on {addr}"))?;
    let worker = Arc::new(Worker {
        jobs: Semaphore::new(limit),
        // Leave a slot available for a normal start even if nothing is predicted correctly.
        predictions: Semaphore::new(limit - 1),
        claims: Mutex::default(),
        status: managed.then(|| watch::Sender::new(Default::default())),
    });
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let update_signal = managed
        .then(|| tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1()))
        .transpose()?;
    let update = async {
        let Some((mut requested, jobs)) = update_signal.zip(worker.status.as_ref()) else {
            return std::future::pending().await;
        };
        requested.recv().await;
        jobs.subscribe()
            .wait_for(|active| active.is_empty())
            .await?;
        Ok(())
    };
    tokio::pin!(update);
    let connections = Arc::new(Semaphore::new(2 * limit + 16));
    let address = listener.local_addr()?;
    eprintln!("Listening on {address} ({limit} slots)");
    let report = status::report(worker.status.as_ref(), address);
    tokio::pin!(report);
    loop {
        // Returning lets the runtime drop every job, its temp directory
        // and its kill-on-drop FFmpeg process, including suspended predictions.
        let (sock, _) = tokio::select! {
            accepted = listener.accept() => accepted?,
            result = &mut report => return result,
            result = &mut update => return result,
            _ = terminate.recv() => return Ok(()),
            _ = tokio::signal::ctrl_c() => return Ok(()),
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let worker = worker.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = serve(&worker, sock, &key).await {
                eprintln!("Job ended: {e:#}");
            }
        });
    }
}

async fn serve(worker: &Worker, sock: TcpStream, key: &[u8; 32]) -> Result<()> {
    let (mut tx, mut rx) = connect(sock, key, false).await?;
    let (kind, header) = timeout(Duration::from_secs(10), rx.recv()).await??;
    ensure!(kind == REQUEST, "expected request");
    let Request { job, predict } = serde_json::from_slice(&header)?;
    job.validate()?;
    if !predict {
        let claim = worker.claims.lock().unwrap().remove(&job);
        if let Some(claim) = claim {
            match claim.send((tx, rx)) {
                Ok(()) => return Ok(()),
                Err(pair) => (tx, rx) = pair,
            }
        }
    }
    let Ok(_slot) = worker.jobs.try_acquire() else {
        return tx.send(ERROR, b"worker at capacity").await;
    };
    let prediction = if predict {
        let Ok(permit) = worker.predictions.try_acquire() else {
            return tx.send(ERROR, b"no spare prediction slot").await;
        };
        Some(permit)
    } else {
        None
    };

    // Track the slot before its first await. The idle update check and job
    // admission run on the same current-thread runtime.
    let activity = Activity::start(worker.status.as_ref(), predict);
    let dir = tempfile::Builder::new().prefix("jrt-").tempdir()?;
    let file = File::create(dir.path().join("input")).await?;
    let (progress, received) = watch::channel(0u64);
    let (pause, paused) = watch::channel(false);
    let (output, ready) = oneshot::channel();
    let (claim, wait) = oneshot::channel();
    let mut original = None;
    let mut adoption = None;
    if predict {
        {
            let mut claims = worker.claims.lock().unwrap();
            ensure!(!claims.contains_key(&job), "already predicted");
            claims.insert(job.clone(), claim);
        }
        original = Some(tx);
        adoption = Some((wait, output));
    } else {
        tx.send(UPLOAD, &[]).await?;
        output.send(tx).ok();
    }

    // The predictive connection keeps uploading even after a player claims
    // the job. Only the player gets segments and controls the running encoder.
    let input = async {
        if let Some(mut tx) = original {
            tx.send(UPLOAD, &[]).await?;
            receive(&mut rx, file, job.size, progress, &pause, &activity).await?;
            tx.send(DONE, &[]).await?;
            std::future::pending::<Result<()>>().await
        } else {
            receive(&mut rx, file, job.size, progress, &pause, &activity).await?;
            controls(&mut rx, &pause).await
        }
    };
    let encoding = encode(&job, dir.path(), received, paused, ready, &activity);
    let result = if let Some((wait, output)) = adoption {
        let adopt = async {
            let (mut tx, mut rx) = timeout(Duration::from_secs(180), wait).await??;
            drop(prediction);
            tx.send(CLAIMED, &[]).await?;
            activity.update(|s| {
                s.prediction = false;
                s.paused = false;
            });
            output
                .send(tx)
                .map_err(|_| anyhow::anyhow!("encoder stopped"))?;
            controls(&mut rx, &pause).await
        };
        tokio::select! {
            result = input => result,
            result = adopt => result,
            result = encoding => result,
        }
    } else {
        tokio::select! {
            result = input => result,
            result = encoding => result,
        }
    };
    if predict {
        worker
            .claims
            .lock()
            .unwrap()
            .retain(|_, sender| !sender.is_closed());
    }
    result
}

fn control(pause: &watch::Sender<bool>, msg: &[u8]) -> Result<()> {
    match msg {
        b"p" => pause.send(true)?,
        b"u" => pause.send(false)?,
        _ => bail!("invalid control"),
    }
    Ok(())
}

async fn controls(rx: &mut Rx, pause: &watch::Sender<bool>) -> Result<()> {
    loop {
        let (kind, msg) = rx.recv().await?;
        ensure!(kind == CONTROL, "expected control");
        control(pause, &msg)?;
    }
}

async fn receive(
    rx: &mut Rx,
    mut file: File,
    size: u64,
    progress: watch::Sender<u64>,
    pause: &watch::Sender<bool>,
    activity: &Activity<'_>,
) -> Result<()> {
    let mut n = 0;
    let mut last = 0;
    while n < size {
        let (kind, msg) = timeout(Duration::from_secs(90), rx.recv()).await??;
        if kind == CONTROL {
            control(pause, &msg)?;
            continue;
        }
        ensure!(
            kind == DATA && !msg.is_empty() && msg.len() as u64 <= size - n,
            "invalid upload"
        );
        file.write_all(&msg).await?;
        // Make bytes visible to the independent spool reader before announcing them.
        file.flush().await?;
        n += msg.len() as u64;
        progress.send_replace(n);
        let percent = (100 * u128::from(n) / u128::from(size)) as u8;
        if percent != last {
            activity.update(|s| s.upload = percent);
            last = percent;
        }
    }
    Ok(())
}

async fn encode(
    job: &Job,
    dir: &Path,
    mut received: watch::Receiver<u64>,
    paused: watch::Receiver<bool>,
    ready: oneshot::Receiver<Tx>,
    activity: &Activity<'_>,
) -> Result<()> {
    let mut out = Output {
        activity,
        ready,
        tx: None,
        paused,
        next: job.first,
        init: job.mp4,
    };
    let result = async {
        if job.stream {
            received.wait_for(|n| *n > 0).await?;
            let pipe_dir = tempfile::tempdir_in(dir)?;
            let live = run_ffmpeg(job, pipe_dir.path(), Some(received.clone()), &mut out).await;
            // Retry from a seekable file only if nothing was published. Never
            // mix two encoding timelines in the same playback.
            if live.is_ok() || out.next != job.first || out.init != job.mp4 {
                return live;
            }
            eprintln!("Pipe failed before first segment, retrying with complete file");
            activity.update(|s| {
                s.encoding = false;
                s.paused = false;
                s.duration = None;
                s.elapsed = None;
                s.speed = None;
            });
        }
        received.wait_for(|n| *n == job.size).await?;
        run_ffmpeg(job, dir, None, &mut out).await
    }
    .await;
    if let Err(err) = &result
        && let Some(tx) = &mut out.tx
    {
        let _ = tx.send(ERROR, err.to_string().as_bytes()).await;
    }
    result
}

struct Output<'a> {
    activity: &'a Activity<'a>,
    ready: oneshot::Receiver<Tx>,
    tx: Option<Tx>,
    paused: watch::Receiver<bool>,
    next: i32,
    init: bool,
}

async fn run_ffmpeg(
    job: &Job,
    dir: &Path,
    stream: Option<watch::Receiver<u64>>,
    out: &mut Output<'_>,
) -> Result<()> {
    let mut args = job.args.clone();
    let input = args
        .iter()
        .position(|s| s == "-i")
        .context("missing input")?;
    if stream.is_some() {
        args[input + 1] = "pipe:0".into();
    }
    args.splice(
        input..input,
        [
            "-protocol_whitelist".into(),
            if stream.is_some() { "pipe" } else { "file" }.into(),
        ],
    );
    let mut child = Command::new(ffmpeg())
        .env_remove("JRT_KEY")
        .current_dir(dir)
        .args(["-hide_banner", "-nostdin"])
        .args(args)
        .args(["-hls_flags", "temp_file", "jrt.m3u8"])
        .stdin(if stream.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("launching FFmpeg")?;
    eprintln!(
        "FFmpeg running ({})",
        if stream.is_some() { "pipe" } else { "file" }
    );
    let stdin = child.stdin.take();
    let feed = async {
        if let (Some(mut pipe), Some(mut bytes)) = (stdin, stream) {
            let mut source =
                File::open(dir.parent().context("missing spool")?.join("input")).await?;
            let mut sent = 0;
            while sent < job.size {
                let end = *bytes.wait_for(|n| *n > sent).await?;
                let n = tokio::io::copy(&mut (&mut source).take(end - sent), &mut pipe).await?;
                ensure!(n > 0, "unexpected spool EOF");
                sent += n;
            }
            pipe.shutdown().await?;
        }
        std::future::pending::<Result<()>>().await
    };
    tokio::select! {
        result = feed => result,
        result = monitor(job, dir, &mut child, out) => result,
    }
}

async fn monitor(job: &Job, dir: &Path, child: &mut Child, out: &mut Output<'_>) -> Result<()> {
    out.activity.update(|s| s.encoding = true);
    let mut diagnostics = out.activity.diagnostics(&job.args);
    let mut stderr = child.stderr.take().unwrap();
    let mut buf = [0; 8192];
    let mut logs = true;
    let mut tick = interval(Duration::from_millis(60));
    let mut stopped = false;
    loop {
        tokio::select! {
            tx = &mut out.ready, if out.tx.is_none() => out.tx = Some(tx?),
            read = stderr.read(&mut buf), if logs => {
                let n = read?;
                logs = n != 0;
                if let Some(diagnostics) = &mut diagnostics {
                    diagnostics.read(&buf[..n], out.activity);
                }
                if let Some(tx) = &mut out.tx && logs {
                    tx.send(LOG, &buf[..n]).await?;
                }
                continue;
            }
            _ = tick.tick() => {}
        }
        let status = child.try_wait()?;
        // FFmpeg renames the completed temporary file into place. Keep two
        // segments for Jellyfin's look-ahead check, then suspend unclaimed work.
        let warm = dir
            .join(format!("jrt{}.{}", job.first + 1, job.ext()))
            .exists();
        let suspend = *out.paused.borrow() || (out.tx.is_none() && warm);
        if suspend != stopped && status.is_none() {
            let pid = Pid::from_raw(child.id().context("missing FFmpeg pid")? as i32);
            kill(
                pid,
                Some(if suspend {
                    Signal::SIGSTOP
                } else {
                    Signal::SIGCONT
                }),
            )?;
            stopped = suspend;
            out.activity.update(|s| s.paused = stopped);
        }
        let Some(tx) = &mut out.tx else {
            if let Some(status) = status {
                ensure!(status.success(), "prediction failed: {status}");
                if !stopped {
                    stopped = true;
                    out.activity.update(|s| s.paused = true);
                }
            }
            continue;
        };
        while dir.join(format!("jrt{}.{}", out.next, job.ext())).exists() {
            if out.init {
                segment(tx, dir, job, -1).await?;
                out.init = false;
            }
            segment(tx, dir, job, out.next).await?;
            out.activity.update(|s| s.segments += 1);
            out.next = out.next.checked_add(1).context("segment overflow")?;
        }
        if let Some(status) = status {
            ensure!(
                status.success() && out.next > job.first,
                "FFmpeg produced no usable transcode ({status})"
            );
            let playlist = tokio::fs::read(dir.join("jrt.m3u8")).await?;
            tx.send(PLAYLIST, &(playlist.len() as u64).to_be_bytes())
                .await?;
            for chunk in playlist.chunks(CHUNK) {
                tx.send(DATA, chunk).await?;
            }
            return tx.send(DONE, &[]).await;
        }
    }
}

async fn segment(tx: &mut Tx, dir: &Path, job: &Job, index: i32) -> Result<()> {
    let path = dir.join(format!("jrt{index}.{}", job.ext()));
    let mut file = File::open(&path).await?;
    let size = file.metadata().await?.len();
    ensure!(size > 0, "empty segment");
    let mut header = index.to_be_bytes().to_vec();
    header.extend_from_slice(&size.to_be_bytes());
    tx.send(SEGMENT, &header).await?;
    let mut buf = vec![0; CHUNK];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        tx.send(DATA, &buf[..n]).await?;
    }
    tokio::fs::remove_file(path).await?;
    Ok(())
}

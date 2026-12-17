use crate::{
    job::{Job, Request},
    wire::*,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{Read, Write},
    path::Path,
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::TcpStream, sync::mpsc, time::timeout};

pub async fn run(addr: String, key: [u8; 32], predict: bool, args: Vec<String>) -> Result<()> {
    let (job, file, prefix) = Job::prepare(args)?;
    let (mut tx, mut rx) = connect(
        timeout(Duration::from_secs(10), TcpStream::connect(addr)).await??,
        &key,
        true,
    )
    .await?;
    let req = Request { job, predict };
    tx.send(REQUEST, &serde_json::to_vec(&req)?).await?;
    let (mode, msg) = timeout(Duration::from_secs(15), rx.recv()).await??;
    match mode {
        ERROR => bail!("{}", String::from_utf8_lossy(&msg)),
        CLAIMED => eprintln!("Using predicted transcode"),
        UPLOAD => eprintln!("Remote transcode, streaming input = {}", req.job.stream),
        _ => bail!("invalid worker response"),
    }
    let mut next = if req.job.mp4 { -1 } else { req.job.first };
    let mut input = tokio::fs::File::from_std(file);
    // Avoid tokio::io::stdin: blocking reads on that handle would keep a finished
    // Jellyfin job alive until its parent closed the pipe.
    let (keys, mut commands) = mpsc::channel(16);
    std::thread::spawn(move || {
        for byte in std::io::stdin().lock().bytes().map_while(Result::ok) {
            if keys.blocking_send(byte).is_err() {
                break;
            }
        }
    });

    let upload = async {
        let mut remaining = if mode == UPLOAD { req.job.size } else { 0 };
        let mut buf = vec![0; CHUNK];
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    None | Some(b'q') => return Ok(()),
                    Some(b'p' | b'c') => tx.send(CONTROL, b"p").await?,
                    Some(b'u' | b'\n') => tx.send(CONTROL, b"u").await?,
                    _ => {}
                },
                read = input.read(&mut buf), if remaining > 0 => {
                    let n = read?;
                    ensure!(n > 0 && n as u64 <= remaining, "input changed during upload");
                    tx.send(DATA, &buf[..n]).await?;
                    remaining -= n as u64;
                }
            }
        }
    };

    let download = async {
        loop {
            let (kind, msg) = rx.recv().await?;
            match kind {
                DONE => return Ok(()),
                ERROR => bail!("remote FFmpeg failed: {}", String::from_utf8_lossy(&msg)),
                LOG => std::io::stderr().write_all(&msg)?,
                SEGMENT if !predict => {
                    ensure!(msg.len() == 12, "invalid segment header");
                    let index = i32::from_be_bytes(msg[..4].try_into()?);
                    let mut left = u64::from_be_bytes(msg[4..].try_into()?);
                    ensure!(index == next && left > 0, "unexpected segment {index}");
                    let path = format!("{prefix}{index}.{}", req.job.ext());
                    let mut tmp =
                        tempfile::NamedTempFile::new_in(Path::new(&path).parent().unwrap())?;
                    while left > 0 {
                        let (kind, chunk) = rx.recv().await?;
                        ensure!(
                            kind == DATA && !chunk.is_empty() && chunk.len() as u64 <= left,
                            "invalid segment data"
                        );
                        tmp.write_all(&chunk)?;
                        left -= chunk.len() as u64;
                    }
                    tmp.persist(path)?;
                    next = if index < 0 {
                        req.job.first
                    } else {
                        index.checked_add(1).context("segment overflow")?
                    };
                }
                PLAYLIST if !predict => {
                    let base = Path::new(&prefix)
                        .file_name()
                        .context("playlist prefix")?
                        .to_string_lossy();
                    let mut tmp =
                        tempfile::NamedTempFile::new_in(Path::new(&prefix).parent().unwrap())?;
                    let length = u64::from_be_bytes(msg.as_slice().try_into()?);
                    ensure!(length <= 16 * 1024 * 1024, "oversize playlist");
                    let mut list = Vec::with_capacity(length as usize);
                    while list.len() < length as usize {
                        let (kind, chunk) = rx.recv().await?;
                        ensure!(
                            kind == DATA
                                && !chunk.is_empty()
                                && list.len() + chunk.len() <= length as usize,
                            "invalid playlist data"
                        );
                        list.extend_from_slice(&chunk);
                    }
                    for line in String::from_utf8(list)?.lines() {
                        writeln!(tmp, "{}", line.replace("jrt", &base))?;
                    }
                    tmp.persist(format!("{prefix}.m3u8"))?;
                }
                _ => bail!("unexpected response"),
            }
        }
    };
    tokio::select! {
        result = upload => result,
        result = download => result,
    }
}

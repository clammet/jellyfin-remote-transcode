//! Local snapshots for the menu bar app. Never put paths, FFmpeg arguments,
//! log messages or credentials in the status stream.
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io::Read,
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{oneshot, watch},
};

pub type Jobs = watch::Sender<BTreeMap<u64, Stream>>;

#[derive(Serialize, Default)]
pub struct Stream {
    id: u64,
    pub prediction: bool,
    pub upload: u8,
    pub encoding: bool,
    pub paused: bool,
    pub segments: u32,
    pub duration: Option<f64>,
    pub elapsed: Option<f64>,
    pub speed: Option<f64>,
}

// A slow UI can skip intermediate snapshots without blocking an encoder.
pub async fn report(jobs: Option<&Jobs>, address: SocketAddr) -> anyhow::Result<()> {
    let Some(jobs) = jobs else {
        return std::future::pending().await;
    };
    // A detached thread, like the bridge's stdin reader, doesn't prevent
    // runtime shutdown on SIGTERM. EOF also cleans up after an app crash.
    let (closed, mut eof) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = closed.send(());
    });
    let mut changes = jobs.subscribe();
    let mut pipe = tokio::io::stdout();
    let publish = async {
        loop {
            let mut data = {
                let current = changes.borrow_and_update();
                let streams: Vec<_> = current.values().collect();
                serde_json::to_vec(&serde_json::json!({ "address": address, "streams": streams }))?
            };
            data.push(b'\n');
            pipe.write_all(&data).await?;
            pipe.flush().await?;
            changes.changed().await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        result = publish => result,
        _ = &mut eof => Ok(()),
    }
}

// Own one entry for the entire slot lifetime, including retries and adoption.
// Cancellation of any branch of serve() drops the entry as well.
pub struct Activity<'a> {
    jobs: Option<&'a Jobs>,
    id: u64,
}

impl<'a> Activity<'a> {
    pub fn start(jobs: Option<&'a Jobs>, prediction: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if let Some(jobs) = jobs {
            jobs.send_modify(|all| {
                all.insert(
                    id,
                    Stream {
                        id,
                        prediction,
                        ..Stream::default()
                    },
                );
            });
        }
        Self { jobs, id }
    }

    pub fn update(&self, change: impl FnOnce(&mut Stream)) {
        if let Some(jobs) = self.jobs {
            jobs.send_modify(|all| change(all.get_mut(&self.id).unwrap()));
        }
    }

    pub fn diagnostics(&self, args: &[String]) -> Option<Diagnostics> {
        self.jobs?;
        let seek = args
            .windows(2)
            .find(|pair| pair[0] == "-ss")
            .map_or(Some(0.0), |pair| seconds(&pair[1]));
        Some(Diagnostics {
            line: Vec::new(),
            seek,
        })
    }
}

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        if let Some(jobs) = self.jobs {
            jobs.send_modify(|all| {
                all.remove(&self.id);
            });
        }
    }
}

// Observe FFmpeg's existing stderr without buffering or changing what Jellyfin
// receives. Progress records end in CR and can straddle arbitrary reads.
pub struct Diagnostics {
    line: Vec<u8>,
    seek: Option<f64>,
}

fn seconds(value: &str) -> Option<f64> {
    let mut time = 0.0;
    for part in value.split(':') {
        time = time * 60.0 + part.parse::<f64>().ok()?;
    }
    (time.is_finite() && time >= 0.0).then_some(time)
}

impl Diagnostics {
    pub fn read(&mut self, bytes: &[u8], activity: &Activity) {
        for &b in bytes {
            if matches!(b, b'\n' | b'\r') {
                if let Ok(line) = std::str::from_utf8(&self.line) {
                    self.parse(line.trim(), activity);
                }
                self.line.clear();
            } else if self.line.len() < 1024 {
                self.line.push(b);
            }
        }
    }

    fn parse(&self, line: &str, activity: &Activity) {
        if let Some(value) = line.strip_prefix("Duration: ") {
            let duration = seconds(value.split(',').next().unwrap())
                .zip(self.seek)
                .map(|(total, seek)| total - seek)
                .filter(|d| *d > 0.0);
            activity.update(|s| s.duration = duration);
        } else if line.starts_with("frame=")
            || line.starts_with("size=")
            || line.starts_with("Lsize=")
        {
            let field = |name| line.split_once(name)?.1.split_whitespace().next();
            let elapsed = field("time=").and_then(seconds);
            let speed = field("speed=")
                .and_then(|v| v.strip_suffix('x')?.parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n > 0.0);
            activity.update(|s| {
                s.elapsed = elapsed;
                s.speed = speed;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fragmented_ffmpeg_progress_and_accounts_for_seek() {
        let jobs = Jobs::new(BTreeMap::new());
        let activity = Activity::start(Some(&jobs), false);
        let mut log = activity
            .diagnostics(&["-ss".into(), "00:00:04.250".into()])
            .unwrap();
        for chunk in b"  Duration: 01:00:04.50, start: 0.000, bitrate: N/A\n\
                       frame=  72 fps= 42 time=00:00:02.50 bitrate=N/A speed= 1.2x elapsed=0:00:02.00\r"
            .chunks(7)
        {
            log.read(chunk, &activity);
        }
        let current = jobs.borrow();
        let stream = &current[&activity.id];
        assert_eq!(stream.duration, Some(3600.25));
        assert_eq!(stream.elapsed, Some(2.5));
        assert_eq!(stream.speed, Some(1.2));
    }

    #[test]
    fn unknown_duration_and_invalid_times_remain_unavailable() {
        let jobs = Jobs::new(BTreeMap::new());
        let activity = Activity::start(Some(&jobs), false);
        let mut log = activity.diagnostics(&[]).unwrap();
        log.read(
            b"  Duration: N/A, start: 0.0\nsize= N/A time=N/A speed=N/A\r",
            &activity,
        );
        let current = jobs.borrow();
        let stream = &current[&activity.id];
        assert!(stream.duration.is_none() && stream.elapsed.is_none() && stream.speed.is_none());
    }
}

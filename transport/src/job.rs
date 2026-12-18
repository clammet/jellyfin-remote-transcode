use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq, Hash)]
pub struct Job {
    // File identity and normalized arguments together are the prediction key.
    source: String,
    pub size: u64,
    pub stream: bool,
    pub args: Vec<String>,
    pub first: i32,
    pub mp4: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Request {
    pub job: Job,
    pub predict: bool,
    #[serde(default)]
    pub prefetch: bool,
}

fn value_index(args: &[String], flag: &str) -> Result<usize> {
    let index = args
        .iter()
        .position(|v| v == flag)
        .with_context(|| format!("missing {flag}"))?;
    ensure!(
        index + 1 < args.len() && !args[index + 1..].iter().any(|v| v == flag),
        "invalid {flag}"
    );
    Ok(index + 1)
}

impl Job {
    pub fn prepare(mut args: Vec<String>) -> Result<(Self, File, String)> {
        let input = value_index(&args, "-i")?;
        let path = args[input].strip_prefix("file:").unwrap_or(&args[input]);
        let mut file = File::open(path).context("opening media")?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() > 0,
            "expected a non-empty file"
        );
        let stamp = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let source = hex::encode(Sha256::digest(format!("{stamp}:{path}")));
        let stream = !args.contains(&"-ss".to_owned()) && streamable(&mut file, path, meta.len())?;
        file.rewind()?;
        args[input] = "input".into();
        let output = args.pop().context("missing playlist")?;
        let prefix = output
            .strip_suffix(".m3u8")
            .context("expected HLS playlist")?;
        let first = args[value_index(&args, "-start_number")?].parse()?;
        let mp4 = args[value_index(&args, "-hls_segment_type")?] == "fmp4";
        let segment = value_index(&args, "-hls_segment_filename")?;
        let ext = if mp4 { "mp4" } else { "ts" };
        ensure!(
            args[segment] == format!("{prefix}%d.{ext}"),
            "unexpected HLS segment pattern"
        );
        args[segment] = format!("jrt%d.{ext}");
        if mp4 {
            let init = value_index(&args, "-hls_fmp4_init_filename")?;
            args[init] = "jrt-1.mp4".into();
        }
        let job = Self {
            source,
            size: meta.len(),
            stream,
            args,
            first,
            mp4,
        };
        job.validate()?;
        Ok((job, file, prefix.to_string()))
    }

    pub fn timestamp(ms: u64) -> String {
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            ms / 3600000,
            ms / 60000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    }

    // Only collapse seeks that address the same point on Jellyfin's VOD
    // timeline. Arbitrary -ss offsets and remux jobs keep their exact identity.
    pub fn cache_profile(&self, segment_ms: u64) -> Self {
        let mut profile = self.clone();
        if segment_ms == 0 || !profile.args.iter().any(|a| a == "-copyts") {
            return profile;
        }
        if let Ok(i) = value_index(&profile.args, "-ss") {
            let Some(ms) = segment_ms.checked_mul(self.first as u64) else {
                return profile;
            };
            let offset = Self::timestamp(ms);
            if profile.args[i] != offset {
                return profile;
            }
            profile.args.drain(i - 1..=i);
        } else if self.first != 0 {
            return profile;
        }
        let start = value_index(&profile.args, "-start_number").unwrap();
        profile.args[start] = "0".into();
        profile.first = 0;
        profile.stream = false;
        profile
    }

    pub fn ext(&self) -> &'static str {
        if self.mp4 { "mp4" } else { "ts" }
    }

    // Accept Jellyfin's single-input VOD shape. The worker owns all file names.
    // The shared key grants trust to supply codec/filter options to FFmpeg.
    pub fn validate(&self) -> Result<()> {
        let a = &self.args;
        ensure!(
            self.size > 0 && self.first >= 0 && self.first < i32::MAX - 1,
            "invalid size or start"
        );
        let val = |flag| -> Result<&str> { Ok(&a[value_index(a, flag)?]) };
        ensure!(
            val("-i")? == "input"
                && val("-hls_playlist_type")? == "vod"
                && val("-hls_segment_filename")? == format!("jrt%d.{}", self.ext())
                && val("-start_number")? == self.first.to_string()
                && val("-hls_segment_type")? == if self.mp4 { "fmp4" } else { "mpegts" },
            "invalid HLS job"
        );
        if self.mp4 {
            ensure!(
                val("-hls_fmp4_init_filename")? == "jrt-1.mp4",
                "invalid init file"
            );
        } else {
            ensure!(
                !a.iter().any(|arg| arg == "-hls_fmp4_init_filename"),
                "unexpected init file"
            );
        }
        // Keep the flag vocabulary explicit. Only codec, stream and filter
        // settings can have a stream specifier, never the input or HLS paths.
        const FLAGS: &[&str] = &[
            "-y",
            "-sn",
            "-dn",
            "-an",
            "-vn",
            "-copyts",
            "-start_at_zero",
            "-re",
            "-noautorotate",
            "-noautoscale",
        ];
        const OPTIONS: &[&str] = &[
            "-i",
            "-f",
            "-analyzeduration",
            "-probesize",
            "-ss",
            "-fflags",
            "-readrate",
            "-readrate_catchup",
            "-map",
            "-map_metadata",
            "-map_chapters",
            "-async",
            "-avoid_negative_ts",
            "-max_muxing_queue_size",
            "-max_delay",
            "-hls_time",
            "-hls_segment_type",
            "-start_number",
            "-hls_segment_filename",
            "-hls_fmp4_init_filename",
            "-hls_playlist_type",
            "-hls_list_size",
            "-hls_segment_options",
            "-hls_ts_options",
            "-init_hw_device",
            "-filter_hw_device",
        ];
        const STREAM_OPTIONS: &[&str] = &[
            "-codec",
            "-c",
            "-acodec",
            "-vcodec",
            "-profile",
            "-level",
            "-preset",
            "-prio_speed",
            "-crf",
            "-tune",
            "-b",
            "-ab",
            "-vb",
            "-ar",
            "-ac",
            "-q",
            "-qmin",
            "-qmax",
            "-vbr",
            "-r",
            "-fps_mode",
            "-display_rotation",
            "-vsync",
            "-tag",
            "-bf",
            "-strict",
            "-maxrate",
            "-minrate",
            "-bufsize",
            "-g",
            "-keyint_min",
            "-sc_threshold",
            "-force_key_frames",
            "-x264opts",
            "-x265-params",
            "-svtav1-params",
            "-pix_fmt",
            "-vf",
            "-af",
            "-filter",
            "-bsf",
            "-color_primaries",
            "-color_trc",
            "-colorspace",
            "-color_range",
            "-hwaccel",
            "-hwaccel_output_format",
            "-hwaccel_device",
            "-extra_hw_frames",
            "-hwaccel_flags",
            "-compression_level",
            "-mbbrc",
            "-rc_init_occupancy",
            "-spatial-aq",
            "-aq-strength",
            "-quality",
            "-vbaq",
            "-aq_mode",
            "-header_insertion_mode",
            "-gops_per_idr",
            "-low_power",
            "-rc",
            "-rc_mode",
            "-rc-lookahead",
            "-cq",
            "-global_quality",
            "-async_depth",
            "-sei",
            "-flags",
            "-threads",
        ];
        let mut iter = a.iter();
        let mut output = false;
        let mut hls = false;
        while let Some(opt) = iter.next() {
            if FLAGS.contains(&opt.as_str()) {
                continue;
            }
            let base = opt.split(':').next().unwrap();
            ensure!(
                OPTIONS.contains(&opt.as_str()) || STREAM_OPTIONS.contains(&base),
                "unsupported FFmpeg option {opt}"
            );
            let value = iter.next().context("missing option value")?;
            if opt == "-i" {
                output = true;
            }
            if output && opt == "-f" {
                ensure!(!hls && value == "hls", "expected one HLS muxer");
                hls = true;
            }
            ensure!(
                !value.contains("://")
                    && !value.contains("file:")
                    && !value.contains("movie=")
                    && !value.contains("subtitles=")
                    && !value.contains("drawtext="),
                "external resource in options"
            );
        }
        ensure!(hls, "missing HLS output");
        Ok(())
    }
}

// ISO BMFF can be piped if the initialization metadata precedes media data.
// Read only box headers, including extended 64-bit sizes, never the payload.
fn streamable(file: &mut File, path: &str, len: u64) -> Result<bool> {
    let ext = Path::new(path)
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let mut signature = [0u8; 8];
    if len >= 8 {
        file.read_exact(&mut signature)?;
    }
    if &signature[4..] != b"ftyp" {
        match ext.as_str() {
            "avi" | "asf" | "wmv" | "rm" | "rmvb" | "mxf" => return Ok(false),
            "mp4" | "m4v" | "mov" | "m4a" | "3gp" | "3g2" | "ismv" => {}
            _ => return Ok(true),
        }
    }
    let mut pos = 0;
    while len - pos >= 8 {
        file.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head)?;
        let kind = &head[4..];
        if kind == b"mdat" {
            return Ok(false);
        }
        let mut size = u32::from_be_bytes(head[..4].try_into()?) as u64;
        if size == 1 {
            if len - pos < 16 {
                return Ok(false);
            }
            let mut extended = [0u8; 8];
            file.read_exact(&mut extended)?;
            size = u64::from_be_bytes(extended);
            if size < 16 {
                return Ok(false);
            }
        }
        if size < 8 || size > len - pos {
            return Ok(false);
        }
        if kind == b"moov" {
            return Ok(true);
        }
        pos += size;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn detects_extended_boxes_and_rejects_truncation() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"\x00\x00\x00\x01ftyp")?;
        file.write_all(&16u64.to_be_bytes())?;
        file.write_all(b"\x00\x00\x00\x08moov")?;
        file.rewind()?;
        assert!(streamable(&mut file, "video.bin", 24)?);
        file.rewind()?;
        assert!(!streamable(&mut file, "video.mp4", 21)?);
        file.rewind()?;
        assert!(!streamable(&mut file, "video.mp4", 12)?);
        Ok(())
    }

    #[test]
    fn prediction_identity_and_worker_path_validation() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(b"media")?;
        let path = file.path().to_string_lossy().into_owned();
        let prepare = |name: &str, crf: u8| {
            let mut args = vec!["-i".to_string(), path.clone()];
            let flags = format!(
                "-crf {crf} -f hls -hls_playlist_type vod -start_number 0 \
                -hls_segment_type mpegts -hls_segment_filename {name}%d.ts -y {name}.m3u8"
            );
            args.extend(flags.split_whitespace().map(str::to_owned));
            Job::prepare(args).map(|(job, _, _)| job)
        };
        let mut job = prepare("one", 23)?;
        assert_eq!(job, prepare("two", 23)?);
        assert_ne!(job, prepare("two", 25)?);
        file.write_all(b"changed")?;
        assert_ne!(job, prepare("one", 23)?);
        job.args
            .extend(["-hls_segment_filename:v".into(), "other%d.ts".into()]);
        assert!(job.validate().is_err());
        job.args.truncate(job.args.len() - 2);
        job.args.extend(["-i".into(), "other".into()]);
        assert!(job.validate().is_err());
        Ok(())
    }
}

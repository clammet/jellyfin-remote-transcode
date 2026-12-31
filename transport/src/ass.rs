//! An ASS response is independent of the video job. Exchange one bounded
//! document in each direction, without sending a path or launching FFmpeg.
use crate::wire::*;
use anyhow::{Result, bail, ensure};
use std::{
    borrow::Cow,
    collections::HashMap,
    io::{Read, Write},
    time::Duration,
};
use tokio::{net::TcpStream, time::timeout};

const MAX_BYTES: usize = 16 * 1024 * 1024;

async fn send(tx: &mut Tx, track: &[u8]) -> Result<()> {
    for chunk in track.chunks(CHUNK) {
        tx.send(DATA, chunk).await?;
    }
    tx.send(DONE, &[]).await
}

async fn receive(rx: &mut Rx) -> Result<Vec<u8>> {
    let mut track = Vec::new();
    loop {
        let (kind, bytes) = rx.recv().await?;
        match kind {
            DATA if !bytes.is_empty() && track.len() + bytes.len() <= MAX_BYTES => {
                track.extend_from_slice(&bytes);
            }
            DONE if bytes.is_empty() => return Ok(track),
            _ => bail!("invalid or oversized ASS response"),
        }
    }
}

pub async fn bridge(addr: String, key: [u8; 32]) -> Result<()> {
    let mut track = Vec::new();
    std::io::stdin()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut track)?;
    ensure!(track.len() <= MAX_BYTES, "ASS track exceeds 16 MiB");
    let result = timeout(Duration::from_secs(15), async {
        let (mut tx, mut rx) = connect(TcpStream::connect(addr).await?, &key, true).await?;
        tx.send(STRIP_ASS, &[]).await?;
        ensure!(rx.recv().await?.0 == UPLOAD, "worker rejected ASS request");
        send(&mut tx, &track).await?;
        receive(&mut rx).await
    })
    .await??;
    std::io::stdout().lock().write_all(&result)?;
    Ok(())
}

pub async fn serve(mut tx: Tx, mut rx: Rx) -> Result<()> {
    tx.send(UPLOAD, &[]).await?;
    let track = receive(&mut rx).await?;
    let result =
        tokio::task::spawn_blocking(move || simplify(std::str::from_utf8(&track)?)).await??;
    send(&mut tx, result.as_bytes()).await
}

struct Event<'a> {
    index: usize,
    layer: u32,
    start: &'a str,
    end: &'a str,
    style: &'a str,
    body: &'a str,
    text: String,
}

impl<'a> Event<'a> {
    fn parse(index: usize, line: &'a str) -> Option<Self> {
        let mut fields = line.strip_prefix("Dialogue:")?.splitn(10, ',');
        let layer = fields.next()?.trim().parse().ok()?;
        let start = fields.next()?;
        let end = fields.next()?;
        let style = fields.next()?;
        // Skip name, three margins and effect. Commas in text are literal.
        let body = fields.nth(5)?;
        if !body.contains("\\pos(") && !body.contains("\\move(") && !body.contains("\\1a&HFF&") {
            return None;
        }
        Some(Self {
            index,
            layer,
            start,
            end,
            style,
            body,
            text: plain_text(body)?,
        })
    }

    fn alignment(&self) -> &str {
        let Some(i) = self.body.find("\\an") else {
            return "";
        };
        self.body
            .get(i..i + 4)
            .filter(|tag| matches!(tag.as_bytes()[3], b'1'..=b'9'))
            .unwrap_or("")
    }

    fn position(&self) -> Option<&str> {
        let (_, args) = self.body.split_once("\\pos(")?;
        Some(args.split_once(')')?.0)
    }

    fn animated(&self) -> bool {
        self.body.contains("\\t(")
            && self.body.contains("\\alpha")
            && (self.body.contains("\\move(") || self.position().is_some())
    }
}

// Keep literal commas, \N, \h and Unicode intact. Skip malformed blocks
// and vector drawings rather than turning drawing commands into dialogue.
fn plain_text(mut body: &str) -> Option<String> {
    let mut text = String::new();
    while let Some((literal, rest)) = body.split_once('{') {
        text.push_str(literal);
        let (tags, tail) = rest.split_once('}')?;
        if tags.contains('{')
            || tags
                .split("\\p")
                .skip(1)
                .any(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        {
            return None;
        }
        body = tail;
    }
    text.push_str(body);
    (!text.trim().is_empty()).then_some(text)
}

// Require several redundant copies. Ordinary karaoke, signs, outlines and
// animations without a complete backing line are deliberately left alone.
const MIN_LAYERS: usize = 4;

fn simplify_group(group: &[Event<'_>], lines: &mut [Cow<str>]) {
    if group.len() < MIN_LAYERS {
        return;
    }

    // A gradient is often authored as many narrow clips of the same line.
    // Use the style's fill and outline, retaining the original anchor.
    let clipped = |e: &&Event| e.body.contains("\\clip(");
    if let Some(first) = group.iter().find(clipped) {
        let Some(pos) = first.position() else { return };
        let align = first.alignment();
        let same_line = |e: &Event| {
            e.text == first.text
                && e.end == first.end
                && if e.body.contains("\\clip(") {
                    e.position() == Some(pos) && e.alignment() == align
                } else {
                    // An additional transparent fill supplies the outline.
                    e.body.contains("\\1a&HFF&") && e.position().is_none_or(|p| p == pos)
                }
        };
        if group.iter().filter(clipped).count() < MIN_LAYERS || !group.iter().all(same_line) {
            return;
        }
        let line = &lines[first.index];
        let content = line.trim_end_matches(['\r', '\n']);
        let ending = &line[content.len()..];
        let prefix = &content[..content.len() - first.body.len()];
        let replacement = format!("{prefix}{{{align}\\pos({pos})}}{}{ending}", first.text);
        for e in group {
            lines[e.index] = Cow::Borrowed("");
        }
        lines[first.index] = Cow::Owned(replacement);
        return;
    }

    // Letter/syllable overlays can outlast the backing line slightly. Match
    // by start and style, then verify the text and layer before removing any.
    let Some(base) = group.iter().find(|e| {
        e.position().is_some()
            && !e.body.contains("\\t(")
            && !e.body.contains("\\1a&HFF&")
            && !e.body.contains("\\alpha")
    }) else {
        return;
    };
    let overlay = |e: &&Event| {
        e.layer > base.layer
            && e.animated()
            && e.text.chars().take(5).count() <= 4
            && base.text.contains(&e.text)
    };
    if base.text.len() <= 1024 && group.iter().filter(overlay).count() >= MIN_LAYERS {
        for e in group.iter().filter(overlay) {
            lines[e.index] = Cow::Borrowed("");
        }
    }
}

fn simplify(track: &str) -> Result<String> {
    let mut lines = Vec::new();
    let mut groups: HashMap<(&str, &str), Vec<Event>> = HashMap::new();
    let mut events = false;
    for (index, line) in track.split_inclusive('\n').enumerate() {
        ensure!(index < 200_000, "too many ASS lines");
        lines.push(Cow::Borrowed(line));
        let content = line.trim_end_matches(['\r', '\n']);
        let header = content.trim_start_matches('\u{feff}');
        if header.starts_with('[') {
            events = header.eq_ignore_ascii_case("[Events]");
        }
        if !events {
            continue;
        }
        if let Some(format) = content.strip_prefix("Format:") {
            if !format.split(',').map(str::trim).eq([
                "Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV",
                "Effect", "Text",
            ]) {
                events = false;
            }
            continue;
        }
        if let Some(event) = Event::parse(index, content) {
            groups
                .entry((event.start, event.style))
                .or_default()
                .push(event);
        }
    }

    for group in groups.values() {
        simplify_group(group, &mut lines);
    }
    Ok(lines.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_gradient_preserving_timing_position_and_literal_text() {
        let header = "\u{feff}[Events]\r\n";
        let prefix = "Dialogue: 1,0:00:01.41,0:00:06.08,Song,,0,0,0,,";
        let mut track = header.to_owned();
        for y in 0..16 {
            track.push_str(&format!(
                "{prefix}{{\\an8\\clip(0,{y},80,{})\\pos(40,20)}}{{\\k10}}日,{{\\k15}}本\\N語\r\n",
                y + 1
            ));
        }
        let different = track.replacen("40,20", "40,10", 1);
        assert_eq!(simplify(&different).unwrap(), different);
        track.push_str(
            "Dialogue: 0,0:00:01.41,0:00:06.08,Song,,0,0,0,,{\\1a&HFF&\\bord6}日,本\\N語\r\n",
        );
        assert_eq!(
            simplify(&track).unwrap(),
            format!("{header}{prefix}{{\\an8\\pos(40,20)}}日,本\\N語\r\n")
        );
    }

    #[test]
    fn keep_animation_without_matching_visible_backing_text() {
        let mut parts = String::new();
        for ch in "abcd".chars() {
            parts.push_str(&format!("Dialogue: 3,0:00:01.00,0:00:04.50,Song,,0,0,0,,{{\\pos(20,30)\\alpha&HFF&\\t(\\alpha&H00&\\fscx110)}}{ch}\n"));
        }
        let mut track = String::from(
            "[Events]\nDialogue: 0,0:00:01.00,0:00:04.00,Song,,0,0,0,,{\\pos(5,5)\\1a&HFF&}abcd\n",
        );
        track.push_str("Dialogue: 1,0:00:01.00,0:00:04.00,Song,,0,0,0,,{\\pos(5,5)}other\n");
        assert_eq!(
            simplify(&format!("{track}{parts}")).unwrap(),
            format!("{track}{parts}")
        );
        let base = track.replace("other", "abcd");
        assert_eq!(simplify(&format!("{base}{parts}")).unwrap(), base);
    }
}

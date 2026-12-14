//! Only explicit Ctrl+V or /image reads image data. No clipboard access at startup.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs::File,
    io::{Read, Seek, Write},
    process::{Command, Stdio},
};

pub(super) fn file(path: &str, limit: usize) -> Result<String> {
    let input = File::open(path)?;
    ensure!(input.metadata()?.is_file(), "expected a regular image file");
    encode(&read(input)?, limit)
}

pub(super) fn clipboard(limit: usize) -> Result<String> {
    for (program, args) in [
        ("wl-paste", &["--no-newline", "--type", "image/png"][..]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"][..],
        ),
    ] {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
        else {
            continue;
        };
        let data = read(child.stdout.take().context("missing clipboard output")?);
        if data.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        let data = data?;
        if status.success() || !data.is_empty() {
            return encode(&data, limit);
        }
    }
    bail!("No PNG on the clipboard. Use /image PATH or install wl-paste/xclip.")
}

// Bound the source independently of the size of the outgoing data URL.
fn read(input: impl Read) -> Result<Vec<u8>> {
    const MAX: usize = 32 * 1024 * 1024;
    let mut data = vec![];
    input.take(MAX as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= MAX, "image exceeds 32 MiB; resize it first");
    Ok(data)
}

fn url_size(prefix: &str, data: &[u8]) -> usize {
    prefix.len() + data.len().div_ceil(3) * 4
}

fn encode(data: &[u8], limit: usize) -> Result<String> {
    let kind = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if data.starts_with(b"\xff\xd8\xff") {
        "jpeg"
    } else if data.starts_with(b"GIF89a") || data.starts_with(b"GIF87a") {
        "gif"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        bail!("expected a PNG, JPEG, GIF or WebP image")
    };
    let prefix = format!("data:image/{kind};base64,");
    let size = url_size(&prefix, data);
    // Leave room for another attachment and the rest of the turn when possible.
    let target = (limit / 2).min(400_000);
    if size > target && matches!(kind, "png" | "jpeg") {
        match shrink(data, kind, target, limit.min(size - 1)) {
            Ok(url) => return Ok(url),
            Err(e) if size > limit => return Err(e),
            Err(_) => {} // The original still fits without ImageMagick.
        }
    }
    ensure!(
        size <= limit,
        "image exceeds available context; resize it or start /new"
    );
    Ok(prefix + &STANDARD.encode(data))
}

fn shrink(data: &[u8], kind: &str, target: usize, limit: usize) -> Result<String> {
    let mut source = tempfile::tempfile()?;
    source.write_all(data)?;
    // PNG's IHDR gives the dimensions up front. Avoid repeating a no-op thumbnail.
    let mut edges = &[1920, 1280, 896, 512][..];
    if kind == "png"
        && let [_, _, _, _, w, h, ..] = data.as_chunks::<4>().0
    {
        let longest = u32::from_be_bytes(*w).max(u32::from_be_bytes(*h));
        while edges.get(1).is_some_and(|&edge| edge >= longest) {
            edges = &edges[1..];
        }
    }
    let attempts = edges.iter().map(|edge| {
        source.rewind()?;
        let output = Command::new("magick")
            .args([
                "-limit",
                "time",
                "3",
                "-limit",
                "memory",
                "512MiB",
                "-limit",
                "map",
                "0",
                "-limit",
                "disk",
                "0",
                &format!("{kind}:-[0]"),
                "-auto-orient",
                "-thumbnail",
                &format!("{edge}x{edge}>"),
                "-background",
                "white",
                "-alpha",
                "remove",
                "-strip",
                "-quality",
                "85",
                "jpeg:-",
            ])
            .stdin(source.try_clone()?)
            .output()
            .context("install ImageMagick (magick) to resize large images or resize manually")?;
        ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "could not resize image; resize it manually"
        );
        Ok(output.stdout)
    });
    choose_jpeg(target, limit, attempts)
}

fn choose_jpeg(
    target: usize,
    mut limit: usize,
    attempts: impl Iterator<Item = Result<Vec<u8>>>,
) -> Result<String> {
    const PREFIX: &str = "data:image/jpeg;base64,";
    let mut best = None;
    for attempt in attempts {
        let jpeg = match attempt {
            Err(_) if best.is_some() => break,
            other => other?,
        };
        let size = url_size(PREFIX, &jpeg);
        if size <= limit {
            best = Some(jpeg);
            limit = size - 1;
            if size <= target {
                break;
            }
        }
    }
    let jpeg = best
        .context("not enough context for a resized image; start /new or shorten the transcript")?;
    Ok(PREFIX.to_owned() + &STANDARD.encode(jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_includes_prefix_and_padding() {
        let data = b"GIF89a!";
        let expected = "data:image/gif;base64,R0lGODlhIQ==";
        assert_eq!(encode(data, expected.len()).unwrap(), expected);
        assert!(encode(data, expected.len() - 1).is_err());
    }

    #[test]
    fn keeps_smallest_fit_if_later_resize_fails() {
        let attempts = [Ok(vec![1]), Ok(vec![2; 4]), Err(anyhow::anyhow!("failed"))];
        assert_eq!(
            choose_jpeg(20, 40, attempts.into_iter()).unwrap(),
            "data:image/jpeg;base64,AQ=="
        );
    }

    #[test]
    fn oversized_png_fits_as_jpeg() {
        let Ok(png) = Command::new("magick")
            .args([
                "-size",
                "1024x768",
                "gradient:",
                "-define",
                "png:compression-level=0",
                "png:-",
            ])
            .output()
        else {
            return;
        }; // ImageMagick is optional.
        assert!(png.status.success() && png.stdout.len() > 100_000);
        let url = encode(&png.stdout, 100_000).unwrap();
        assert!(url.len() <= 100_000);
        let jpeg = STANDARD
            .decode(url.strip_prefix("data:image/jpeg;base64,").unwrap())
            .unwrap();
        assert!(jpeg.starts_with(b"\xff\xd8\xff") && jpeg.ends_with(b"\xff\xd9"));
    }
}

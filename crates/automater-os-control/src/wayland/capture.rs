// SPDX-License-Identifier: Apache-2.0
//! A one-frame PipeWire consumer. The helper gets only the grant's remote
//! descriptor and returns packed RGBA over a socket. No screenshot files.
#![cfg(target_os = "linux")]
use super::portal::Session;
use automater_wingsuit_core::Rect;
use automater_std::err::{bail, Context, Result};
use std::{
    io::{ErrorKind, Read},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    sync::OnceLock,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const GST: &str = "/usr/bin/gst-launch-1.0";
const MAX_PIXELS: usize = 4096 * 4096;

pub(super) fn available() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| {
        if !Path::new(GST).is_file() { return false }
        let until = Instant::now() + Duration::from_secs(2);
        for element in ["pipewiresrc", "videoconvert", "videoscale", "fdsink"] {
            let Ok(mut probe) = Command::new("/usr/bin/gst-inspect-1.0")
                .args(["--exists", element]).stdin(Stdio::null())
                .stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
            loop {
                match probe.try_wait() {
                    Ok(Some(status)) if status.success() => break,
                    Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
                    _ => {
                        let _ = probe.kill();
                        let _ = probe.wait();
                        return false;
                    }
                }
            }
        }
        true
    })
}

fn frame_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > 8192 || height > 8192 { return None }
    let pixels = width as usize * height as usize;
    (pixels <= MAX_PIXELS).then_some(pixels * 4)
}

fn pipeline(size: (u32, u32), area: Rect) -> Option<Vec<String>> {
    let (width, height) = size;
    frame_len(width, height)?;
    frame_len(area.width, area.height)?;
    let right = width.checked_sub(area.width)?.checked_sub(u32::try_from(area.x).ok()?)?;
    let bottom = height.checked_sub(area.height)?.checked_sub(u32::try_from(area.y).ok()?)?;
    let caps = |w, h| format!("video/x-raw,format=RGBA,width={w},height={h},pixel-aspect-ratio=1/1");
    if (area.width, area.height) == size {
        // Normalize a single display to the portal's logical pointer coordinates.
        return Some(vec!["videoscale".into(), "add-borders=false".into(), "!".into(), caps(width, height)]);
    }
    // A combined stream must have exactly the verified dimensions. Never
    // resample across a boundary or return the full desktop to Lite. The final
    // caps and the receiver both require exactly one monitor's worth of pixels.
    Some(vec![caps(width, height), "!".into(), "videocrop".into(),
        format!("left={}", area.x), format!("top={}", area.y), format!("right={right}"),
        format!("bottom={bottom}"), "!".into(), caps(area.width, area.height)])
}

pub(super) fn take(session: &mut Session, stopped: impl Fn() -> bool) -> Result<Vec<u8>> {
    if !session.kwin_workspace { return frame(session, stopped) }
    let mut last = session.last_crop;
    let pixels = workspace_still(&mut last, || {
        if stopped() { bail!("Wayland capture stopped.") }
        frame(session, &stopped)
    })?;
    session.last_crop = last;
    Ok(pixels)
}

/// KWin repaints the workspace one output at a time on resume. The first
/// crop can be left over from the previous capture. If identical, reopen
/// the same grant once after the repaint. Never retain the picture or
/// fall back to the old crop if the new capture fails.
fn workspace_still(last: &mut Option<u64>, mut grab: impl FnMut() -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    use std::hash::{DefaultHasher, Hasher};
    let fingerprint = |pixels: &[u8]| {
        let mut hash = DefaultHasher::new();
        hash.write(pixels);
        hash.finish()
    };
    let mut pixels = grab()?;
    let mut current = fingerprint(&pixels);
    if *last == Some(current) {
        drop(pixels);
        std::thread::sleep(Duration::from_millis(180));
        pixels = grab()?;
        current = fingerprint(&pixels);
    }
    *last = Some(current);
    Ok(pixels)
}

fn frame(session: &mut Session, stopped: impl Fn() -> bool) -> Result<Vec<u8>> {
    let area = session.area;
    let filters = pipeline(session.dimensions(), area).context("Unsupported Wayland layout.")?;
    let len = frame_len(area.width, area.height).context("Unsupported Wayland screen size.")?;
    let (remote, target) = session.video()?;
    let (mut reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let mut child = Command::new(GST)
        .args(["-q", "pipewiresrc", "fd=0", &target, "num-buffers=1", "!", "videoconvert", "!"])
        .args(filters)
        .args(["!", "fdsink", "fd=1", "sync=false"])
        .stdin(Stdio::from(remote))
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()?;
    let result = receive(&mut reader, &mut child, len, stopped);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn receive(
    reader: &mut UnixStream, child: &mut Child, len: usize, stopped: impl Fn() -> bool,
) -> Result<Vec<u8>> {
    let until = Instant::now() + Duration::from_secs(5);
    let mut bytes = vec![0; len + 1];
    let mut filled = 0;
    loop {
        if stopped() || Instant::now() >= until { bail!("Wayland capture stopped or timed out.") }
        match reader.read(&mut bytes[filled..]) {
            Ok(0) => {
                if let Some(status) = child.try_wait()? {
                    if !status.success() || filled != len { bail!("Incomplete Wayland frame.") }
                    bytes.truncate(len);
                    // JPEG omits alpha. Never let transparency hide pixels
                    // from the person checking the preview.
                    for pixel in bytes.chunks_exact_mut(4) { pixel[3] = 255; }
                    return Ok(bytes);
                }
            }
            Ok(n) => {
                filled += n;
                if filled > len { bail!("Unexpected Wayland frame length.") }
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_capture_crops_before_the_socket_without_rescaling() {
        let screen = Rect { x: 1040, y: 0, width: 1040, height: 720 };
        let filters = pipeline((2080, 720), screen).unwrap().join(" ");
        assert!(filters.contains("width=2080,height=720"));
        assert!(filters.contains("videocrop left=1040 top=0 right=0 bottom=0"));
        assert!(filters.contains("width=1040,height=720"));
        assert!(!filters.contains("videoscale"));
        assert!(pipeline((2079, 720), screen).is_none());
        assert!(pipeline((2080, 720), Rect { x: -1, ..screen }).is_none());
    }

    #[test]
    fn require_exactly_one_complete_frame_and_a_successful_exit() {
        use std::io::Write;
        let sample = |program: &str, data: &[u8], stop| {
            let (mut read, mut write) = UnixStream::pair().unwrap();
            read.set_nonblocking(true).unwrap();
            write.write_all(data).unwrap();
            drop(write);
            let mut child = Command::new(program).spawn().unwrap();
            let result = receive(&mut read, &mut child, 4, || stop);
            child.wait().unwrap();
            result
        };
        let pixel = [1, 2, 3, 0];
        assert_eq!(sample("true", &pixel, false).unwrap(), [1, 2, 3, 255]);
        assert!(sample("true", &pixel[..3], false).is_err());
        assert!(sample("true", &[0; 8], false).is_err());
        assert!(sample("false", &pixel, false).is_err());
        assert!(sample("true", &pixel, true).is_err());
    }

    #[test]
    fn workspace_rechecks_a_repeated_crop_only_once_and_never_reuses_a_failed_read() {
        let mut last = None;
        let mut frames = [1, 1, 2, 2, 2, 2].into_iter();
        let mut next = || workspace_still(&mut last, || Ok(vec![frames.next().context("closed")?]));
        assert_eq!(next().unwrap(), [1]);
        assert_eq!(next().unwrap(), [2]);
        assert_eq!(next().unwrap(), [2]);
        assert!(next().is_err());
    }

    #[test]
    fn only_bounded_rgba_frames_are_allocated() {
        assert_eq!(frame_len(3840, 2160), Some(33_177_600));
        for size in [(0, 1080), (1, u32::MAX), (7680, 4320)] {
            assert_eq!(frame_len(size.0, size.1), None);
        }
    }
}

//! Detached OS target launcher replacing `open` using only `std`.

use std::ffi::OsStr;
use std::io;
use std::process::{Command, Stdio};

/// Open `target` (URL or path) in the user's default handler without blocking.
pub fn that_detached(target: impl AsRef<OsStr>) -> io::Result<()> {
    let target = target.as_ref();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let text = target.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "open target is not valid UTF-8")
        })?;
        if text.is_empty() || text.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | '"')) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "open target contains unsupported control or quote characters",
            ));
        }

        Command::new("cmd")
            .raw_arg(format!("/D /C start \"\" \"{text}\""))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn module_compiles_for_host_platform() {
        let _fn_ptr: fn(&str) -> std::io::Result<()> = |target| super::that_detached(target);
    }
}

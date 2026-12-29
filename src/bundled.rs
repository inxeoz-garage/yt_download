#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
compile_error!("Bundled standalone tools target Linux x86_64");

use flate2::read::GzDecoder;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const YT_DLP_GZ: &[u8] = include_bytes!("../assets/yt-dlp.gz");
const FFMPEG_GZ: &[u8] = include_bytes!("../assets/ffmpeg.gz");
const ARIA2C_GZ: &[u8] = include_bytes!("../assets/aria2c.gz");

#[derive(Debug, Clone)]
pub struct BundledTools {
    pub bin_dir: PathBuf,
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
    pub aria2c: PathBuf,
}

impl BundledTools {
    pub fn extract() -> Result<Self, String> {
        let bin_dir = cache_dir()?;
        fs::create_dir_all(&bin_dir)
            .map_err(|e| format!("Cannot create tool cache {}: {e}", bin_dir.display()))?;
        let yt_dlp = extract_binary(&bin_dir, "yt-dlp", YT_DLP_GZ)?;
        let ffmpeg = extract_binary(&bin_dir, "ffmpeg", FFMPEG_GZ)?;
        let aria2c = extract_binary(&bin_dir, "aria2c", ARIA2C_GZ)?;
        Ok(Self {
            bin_dir,
            yt_dlp,
            ffmpeg,
            aria2c,
        })
    }

    pub fn ytdlp_command(&self) -> Command {
        let mut cmd = Command::new(&self.yt_dlp);
        let existing = env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.bin_dir.clone()];
        paths.extend(env::split_paths(&existing));
        if let Ok(joined) = env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
        cmd
    }
}

fn cache_dir() -> Result<PathBuf, String> {
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or_else(|| "Cannot find cache directory: HOME is unset".to_string())?;
    Ok(base.join("yt-dl-tui").join("bin"))
}

fn signature(data: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn extract_binary(dir: &Path, name: &str, gz: &[u8]) -> Result<PathBuf, String> {
    let dest = dir.join(name);
    let marker = dir.join(format!("{name}.bundle"));
    let sig = signature(gz);
    if dest.is_file()
        && fs::read_to_string(&marker).ok().as_deref() == Some(sig.as_str())
    {
        return Ok(dest);
    }
    let tmp = dir.join(format!("{name}.tmp"));
    {
        let file = fs::File::create(&tmp)
            .map_err(|e| format!("Cannot create {}: {e}", tmp.display()))?;
        let mut writer = io::BufWriter::new(file);
        let mut decoder = GzDecoder::new(gz);
        io::copy(&mut decoder, &mut writer)
            .and_then(|_| writer.flush())
            .map_err(|e| format!("Cannot unpack bundled {name}: {e}"))?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("Cannot set permissions on {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &dest)
        .map_err(|e| format!("Cannot move bundled {name} into place: {e}"))?;
    fs::write(&marker, sig)
        .map_err(|e| format!("Cannot write cache marker for {name}: {e}"))?;
    Ok(dest)
}

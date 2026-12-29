use crate::bundled::BundledTools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackStatus {
    Pending,
    Downloading,
    Done,
    Failed,
    Skipped,
}

impl TrackStatus {
    pub fn label(self) -> &'static str {
        match self {
            TrackStatus::Pending => "pending",
            TrackStatus::Downloading => "active",
            TrackStatus::Done => "done",
            TrackStatus::Failed => "failed",
            TrackStatus::Skipped => "exists",
        }
    }

    pub fn from_label(label: &str) -> Self {
        match label {
            "done" => TrackStatus::Done,
            "failed" => TrackStatus::Failed,
            "exists" => TrackStatus::Skipped,
            _ => TrackStatus::Pending,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Track {
    pub title: String,
    pub url: String,
    pub channel: String,
    pub duration: Option<u64>,
    pub exists: bool,
    pub selected: bool,
    pub status: TrackStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug)]
pub enum WorkerEvent {
    Log { text: String, level: LogLevel },
    Progress { pct: f64 },
    PlaylistLoaded { source: String, tracks: Vec<Track> },
    TrackStatus { index: usize, status: TrackStatus },
    TaskFinished { ok: bool, message: String },
}

type ChildSlot = Arc<Mutex<Option<Child>>>;

#[derive(Clone)]
pub struct JobControl {
    cancel: Arc<AtomicBool>,
    children: Arc<Mutex<Vec<ChildSlot>>>,
}

impl JobControl {
    pub fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            children: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn reset(&self) {
        self.cancel.store(false, Ordering::SeqCst);
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(list) = self.children.lock() {
            for slot in list.iter() {
                if let Ok(mut guard) = slot.lock()
                    && let Some(child) = guard.as_mut()
                {
                    let _ = child.kill();
                }
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn register(&self, child: Child) -> Result<ChildSlot, String> {
        let slot = Arc::new(Mutex::new(Some(child)));
        let mut list = self
            .children
            .lock()
            .map_err(|_| "job lock failed".to_string())?;
        list.push(slot.clone());
        Ok(slot)
    }

    fn unregister(&self, slot: &ChildSlot) {
        if let Ok(mut list) = self.children.lock() {
            list.retain(|entry| !Arc::ptr_eq(entry, slot));
        }
    }

    fn wait_slot(&self, slot: &ChildSlot) -> Result<bool, String> {
        loop {
            if self.is_cancelled() {
                self.request_cancel();
            }
            let status = {
                let mut guard = slot.lock().map_err(|_| "job lock failed".to_string())?;
                let Some(child) = guard.as_mut() else {
                    return Ok(false);
                };
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    *guard = None;
                    Some(status.success())
                } else {
                    None
                }
            };
            if let Some(success) = status {
                return Ok(success);
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
}

fn default_parallel_jobs() -> usize {
    3
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    pub output_dir: PathBuf,
    #[serde(default)]
    pub use_aria2: bool,
    #[serde(default = "default_parallel_jobs")]
    pub parallel_jobs: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CheckpointTrack {
    pub title: String,
    pub url: String,
    pub channel: String,
    pub duration: Option<u64>,
    pub status: String,
    pub selected: bool,
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct Checkpoint {
    pub source: String,
    pub output_dir: PathBuf,
    pub tracks: Vec<CheckpointTrack>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Downloader {
    Native,
    Aria2,
}

impl Downloader {
    pub fn label(self) -> &'static str {
        match self {
            Downloader::Native => "yt-dlp native",
            Downloader::Aria2 => "aria2c",
        }
    }
}

pub fn default_output_dir() -> PathBuf {
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Downloads").join("my_Audio")
}

fn config_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("yt-dl-tui").join("config.json"))
}

pub fn load_config() -> Config {
    let fallback = Config {
        output_dir: default_output_dir(),
        use_aria2: true,
        parallel_jobs: default_parallel_jobs(),
    };
    let Some(path) = config_path() else {
        return fallback;
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Config>(&text).ok())
        .filter(|cfg| !cfg.output_dir.as_os_str().is_empty())
        .unwrap_or(fallback)
}

pub fn save_config(output_dir: &Path, use_aria2: bool, parallel_jobs: usize) {
    let Some(path) = config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let cfg = Config {
        output_dir: output_dir.to_path_buf(),
        use_aria2,
        parallel_jobs: parallel_jobs.clamp(1, 8),
    };
    if let Ok(text) = serde_json::to_string_pretty(&cfg) {
        let _ = fs::write(path, text);
    }
}

fn checkpoint_path() -> Option<PathBuf> {
    config_path().map(|p| p.with_file_name("checkpoint.json"))
}

pub fn load_checkpoint() -> Option<Checkpoint> {
    let path = checkpoint_path()?;
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Checkpoint>(&text).ok()
}

pub fn save_checkpoint(checkpoint: &Checkpoint) {
    let Some(path) = checkpoint_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(checkpoint) {
        let _ = fs::write(path, text);
    }
}

fn normalize_title(value: &str) -> String {
    value.replace('｜', "|")
}

pub fn song_exists(output_dir: &Path, title: &str) -> bool {
    let target = normalize_title(title).to_lowercase();
    if target.is_empty() {
        return false;
    }
    let Ok(entries) = fs::read_dir(output_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.extension().and_then(|e| e.to_str()) == Some("mp3")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|stem| normalize_title(stem).to_lowercase().contains(&target))
                .unwrap_or(false)
    })
}

#[derive(Debug, Clone)]
pub struct Mp3File {
    pub name: String,
    pub size: u64,
}

pub fn scan_library(output_dir: &Path) -> Vec<Mp3File> {
    let Ok(entries) = fs::read_dir(output_dir) else {
        return Vec::new();
    };
    let mut files: Vec<Mp3File> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("mp3") {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_string();
            let size = entry.metadata().ok()?.len();
            Some(Mp3File { name, size })
        })
        .collect();
    files.sort_by_key(|a| a.name.to_lowercase());
    files
}

pub fn tool_status(program: &str, path: Option<&Path>) -> Result<String, String> {
    let flag = if program == "ffmpeg" {
        "-version"
    } else {
        "--version"
    };
    let mut cmd = match path {
        Some(path) => Command::new(path),
        None => Command::new(program),
    };
    let output = cmd
        .arg(flag)
        .output()
        .map_err(|e| format!("{program} not found: {e}"))?;
    if !output.status.success() {
        return Err(format!("{program} {flag} failed"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or("available").trim().to_string())
}

fn classify(line: &str) -> LogLevel {
    if line.contains("ERROR:") || line.starts_with("ERROR") || line.contains("ERROR -") {
        LogLevel::Error
    } else if line.starts_with("WARNING:") {
        LogLevel::Warn
    } else if line.contains("Destination:") || line.contains("Finished") {
        LogLevel::Success
    } else {
        LogLevel::Info
    }
}

fn parse_progress(line: &str) -> Option<f64> {
    if let Some((_, rest)) = line.split_once("[download]") {
        let pct = rest.split_whitespace().next()?;
        return pct.strip_suffix('%')?.parse::<f64>().ok();
    }
    let inner = line.strip_prefix("[#")?;
    let start = inner.find('(')?;
    inner[start + 1..].split_once("%)")?.0.parse::<f64>().ok()
}

fn stream_lines<R: Read>(reader: R, tx: mpsc::Sender<WorkerEvent>) {
    for line in BufReader::new(reader).lines().map_while(Result::ok) {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(pct) = parse_progress(trimmed) {
            let _ = tx.send(WorkerEvent::Progress { pct });
        }
        let _ = tx.send(WorkerEvent::Log {
            text: trimmed.to_string(),
            level: classify(trimmed),
        });
    }
}

fn run_streaming(
    cmd: &mut Command,
    job: &JobControl,
    tx: &mpsc::Sender<WorkerEvent>,
) -> Result<bool, String> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start yt-dlp: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let slot = job.register(child)?;
    let tx_out = tx.clone();
    let tx_err = tx.clone();
    let out_thread = thread::spawn(move || {
        if let Some(out) = stdout {
            stream_lines(out, tx_out);
        }
    });
    let err_thread = thread::spawn(move || {
        if let Some(err) = stderr {
            stream_lines(err, tx_err);
        }
    });
    let success = job.wait_slot(&slot)?;
    job.unregister(&slot);
    let _ = out_thread.join();
    let _ = err_thread.join();
    Ok(success)
}

fn run_capture(cmd: &mut Command, job: &JobControl) -> Result<(bool, String, String), String> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start yt-dlp: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let slot = job.register(child)?;
    let out_thread = thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut out) = stdout {
            let _ = out.read_to_string(&mut buf);
        }
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut err) = stderr {
            let _ = err.read_to_string(&mut buf);
        }
        buf
    });
    let success = job.wait_slot(&slot)?;
    job.unregister(&slot);
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok((success, stdout, stderr))
}

pub fn extract_playlist(
    url: &str,
    output_dir: &Path,
    tools: &BundledTools,
    job: &JobControl,
) -> Result<Vec<Track>, String> {
    let mut cmd = tools.ytdlp_command();
    cmd.arg("--dump-single-json")
        .arg("--flat-playlist")
        .arg("--no-warnings")
        .arg("--ignore-errors")
        .arg(url);
    let (success, stdout, stderr) = run_capture(&mut cmd, job)?;
    if job.is_cancelled() {
        return Err("Extraction cancelled".to_string());
    }
    if !success {
        let detail = stderr.lines().last().unwrap_or("yt-dlp failed");
        return Err(detail.to_string());
    }
    parse_playlist_json(&stdout, output_dir)
}

fn parse_playlist_json(raw: &str, output_dir: &Path) -> Result<Vec<Track>, String> {
    let data: Value =
        serde_json::from_str(raw).map_err(|e| format!("Cannot read playlist JSON: {e}"))?;
    let entries = data
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "No playlist entries found".to_string())?;
    let mut tracks = Vec::new();

    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let direct_url = obj
            .get("url")
            .and_then(Value::as_str)
            .or_else(|| {
                obj.get("formats")
                    .and_then(Value::as_array)
                    .and_then(|formats| formats.first())
                    .and_then(|format| format.get("url"))
                    .and_then(Value::as_str)
            })
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
        let url = direct_url
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={id}"));
        let channel = obj
            .get("channel")
            .or_else(|| obj.get("uploader"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let duration = obj
            .get("duration")
            .and_then(Value::as_f64)
            .map(|d| d as u64)
            .or_else(|| {
                obj.get("duration")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u64>().ok())
            });
        let exists = song_exists(output_dir, &title);
        tracks.push(Track {
            title,
            url,
            channel,
            duration,
            exists,
            selected: !exists,
            status: if exists {
                TrackStatus::Skipped
            } else {
                TrackStatus::Pending
            },
        });
    }
    if tracks.is_empty() {
        return Err("Playlist has no available videos".to_string());
    }
    Ok(tracks)
}

fn download_command(
    url: &str,
    output_dir: &Path,
    downloader: Downloader,
    tools: &BundledTools,
) -> Command {
    let mut cmd = tools.ytdlp_command();
    cmd.arg("--no-playlist")
        .arg("--extract-audio")
        .arg("--audio-format")
        .arg("mp3")
        .arg("--audio-quality")
        .arg("320K")
        .arg("--embed-thumbnail")
        .arg("--write-thumbnail")
        .arg("--add-metadata")
        .arg("--prefer-ffmpeg")
        .arg("--continue")
        .arg("--retry-sleep")
        .arg("linear=2::10")
        .arg("--newline");
    if downloader == Downloader::Aria2 {
        cmd.arg("--downloader")
            .arg("aria2c")
            .arg("--downloader-args")
            .arg(
                "aria2c: -x 4 -s 4 -k 1M --retry-wait=5 --max-tries=0 --timeout=30 --connect-timeout=15",
            );
    }
    cmd.arg("--paths")
        .arg(output_dir)
        .arg("-o")
        .arg("%(title)s.%(ext)s")
        .arg(url);
    cmd
}

pub fn download_track(
    url: &str,
    output_dir: &Path,
    downloader: Downloader,
    tools: &BundledTools,
    job: &JobControl,
    tx: &mpsc::Sender<WorkerEvent>,
) -> Result<bool, String> {
    let mut cmd = download_command(url, output_dir, downloader, tools);
    run_streaming(&mut cmd, job, tx)
}

pub fn download_playlist(
    items: Vec<(usize, String, String)>,
    output_dir: &Path,
    downloader: Downloader,
    tools: &BundledTools,
    concurrency: usize,
    job: &JobControl,
    tx: &mpsc::Sender<WorkerEvent>,
) -> Result<(usize, usize), String> {
    let count = items.len();
    let queue = Arc::new(Mutex::new(VecDeque::from(items)));
    let ok_count = Arc::new(AtomicUsize::new(0));
    let fail_count = Arc::new(AtomicUsize::new(0));
    let workers = concurrency.clamp(1, 8).min(count);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let queue = queue.clone();
        let ok_count = ok_count.clone();
        let fail_count = fail_count.clone();
        let job = job.clone();
        let tx = tx.clone();
        let tools = tools.clone();
        let dir = output_dir.to_path_buf();
        handles.push(thread::spawn(move || loop {
            if job.is_cancelled() {
                break;
            }
            let Some((index, title, url)) = queue
                .lock()
                .ok()
                .and_then(|mut items| items.pop_front())
            else {
                break;
            };
            let (item_tx, item_rx) = mpsc::channel::<WorkerEvent>();
            let forward_tx = tx.clone();
            let forwarder = thread::spawn(move || {
                for event in item_rx {
                    if matches!(event, WorkerEvent::Log { .. }) {
                        let _ = forward_tx.send(event);
                    }
                }
            });
            let _ = tx.send(WorkerEvent::Log {
                text: format!("Downloading: {title}"),
                level: LogLevel::Info,
            });
            let _ = tx.send(WorkerEvent::TrackStatus {
                index,
                status: TrackStatus::Downloading,
            });
            match download_track(&url, &dir, downloader, &tools, &job, &item_tx) {
                Ok(true) => {
                    ok_count.fetch_add(1, Ordering::SeqCst);
                    let _ = tx.send(WorkerEvent::TrackStatus {
                        index,
                        status: TrackStatus::Done,
                    });
                }
                Ok(false) if job.is_cancelled() => {
                    let _ = tx.send(WorkerEvent::TrackStatus {
                        index,
                        status: TrackStatus::Pending,
                    });
                }
                Ok(false) => {
                    fail_count.fetch_add(1, Ordering::SeqCst);
                    let _ = tx.send(WorkerEvent::TrackStatus {
                        index,
                        status: TrackStatus::Failed,
                    });
                    let _ = tx.send(WorkerEvent::Log {
                        text: format!("Failed: {title}"),
                        level: LogLevel::Error,
                    });
                }
                Err(err) => {
                    fail_count.fetch_add(1, Ordering::SeqCst);
                    let _ = tx.send(WorkerEvent::TrackStatus {
                        index,
                        status: TrackStatus::Failed,
                    });
                    let _ = tx.send(WorkerEvent::Log {
                        text: format!("Failed: {title} - {err}"),
                        level: LogLevel::Error,
                    });
                }
            }
            drop(item_tx);
            let _ = forwarder.join();
            if job.is_cancelled() {
                break;
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    Ok((
        ok_count.load(Ordering::SeqCst),
        fail_count.load(Ordering::SeqCst),
    ))
}

pub fn format_duration(seconds: Option<u64>) -> String {
    let Some(total) = seconds else {
        return "--:--".to_string();
    };
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64 / MB;
    if value >= 1.0 {
        format!("{value:.1} MB")
    } else {
        format!("{} KB", bytes / 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_tools() -> BundledTools {
        BundledTools {
            bin_dir: PathBuf::from("/tmp"),
            yt_dlp: PathBuf::from("yt-dlp"),
            ffmpeg: PathBuf::from("ffmpeg"),
            aria2c: PathBuf::from("aria2c"),
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!("yt-dl-tui-test-{name}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_progress_reads_percentage() {
        let line = "[download]  42.7% of   8.31MiB at    3.20MiB/s ETA 00:01";
        assert_eq!(parse_progress(line), Some(42.7));
        assert_eq!(parse_progress("[ExtractAudio] Destination: song.mp3"), None);
    }

    #[test]
    fn classify_marks_log_levels() {
        assert_eq!(classify("ERROR: unsupported url"), LogLevel::Error);
        assert_eq!(classify("WARNING: fallback"), LogLevel::Warn);
        assert_eq!(classify("[ffmpeg] Destination: song.mp3"), LogLevel::Success);
        assert_eq!(classify("[download]  10.0% of 1MiB"), LogLevel::Info);
    }

    #[test]
    fn song_exists_normalizes_bars_and_case() {
        let dir = temp_dir("dedup");
        fs::write(dir.join("Ishq Vishq｜Shahid Kapoor.mp3"), b"").unwrap();
        assert!(song_exists(&dir, "Ishq Vishq|Shahid Kapoor"));
        assert!(song_exists(&dir, "ishq vishq"));
        assert!(!song_exists(&dir, "Different Song"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_playlist_json_marks_existing_tracks() {
        let dir = temp_dir("playlist");
        fs::write(dir.join("First Song｜Channel.mp3"), b"").unwrap();
        let json = r#"{
            "id": "pl",
            "entries": [
                {"id": "abc123", "title": "First Song|Channel", "url": "abc123", "duration": 185},
                {"id": "def456", "title": "Second Song", "url": "https://youtu.be/def456", "channel": "Artist"},
                null
            ]
        }"#;
        let tracks = parse_playlist_json(json, &dir).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].url, "https://www.youtube.com/watch?v=abc123");
        assert!(tracks[0].exists);
        assert!(!tracks[0].selected);
        assert_eq!(tracks[0].status, TrackStatus::Skipped);
        assert_eq!(tracks[0].duration, Some(185));
        assert_eq!(tracks[1].url, "https://youtu.be/def456");
        assert_eq!(tracks[1].channel, "Artist");
        assert!(tracks[1].selected);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_playlist_json_reads_direct_format_urls() {
        let dir = temp_dir("direct");
        let json = r#"{
            "id": "playlist",
            "entries": [
                {"id": "playlist", "title": "Local Track", "formats": [{"url": "http://127.0.0.1:8000/a.m4a"}]}
            ]
        }"#;
        let tracks = parse_playlist_json(json, &dir).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].url, "http://127.0.0.1:8000/a.m4a");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn download_command_uses_mp3_thumbnail_and_metadata() {
        let cmd = download_command("https://youtu.be/abc", Path::new("/tmp/out"), Downloader::Native, &test_tools());
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--audio-format", "mp3"]));
        assert!(args.windows(2).any(|w| w == ["--audio-quality", "320K"]));
        assert!(args.contains(&"--embed-thumbnail".to_string()));
        assert!(args.contains(&"--add-metadata".to_string()));
        assert!(args.windows(2).any(|w| w == ["--paths", "/tmp/out"]));
        assert_eq!(args.last().unwrap(), "https://youtu.be/abc");
    }

    #[test]
    fn run_capture_reports_success_and_output() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("printf 'ok'");
        let (success, stdout, stderr) = run_capture(&mut cmd, &JobControl::new()).unwrap();
        assert!(success);
        assert_eq!(stdout, "ok");
        assert!(stderr.is_empty());
    }

    #[test]
    fn aria2_command_enables_resume_and_retries() {
        let cmd = download_command("https://youtu.be/abc", Path::new("/tmp/out"), Downloader::Aria2, &test_tools());
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.contains(&"--continue".to_string()));
        assert!(args.windows(2).any(|w| w == ["--downloader", "aria2c"]));
        assert!(args.iter().any(|a| a.starts_with("aria2c: -x 4 -s 4")));
        assert!(args.iter().any(|a| a.contains("--max-tries=0")));
    }

    #[test]
    fn parse_progress_reads_aria2_readout() {
        let line = "[#7a4b1c 12MiB/45MiB(26%) CN:4 DL:3.2MiB ETA:10s]";
        assert_eq!(parse_progress(line), Some(26.0));
    }

    #[test]
    fn format_helpers() {
        assert_eq!(format_duration(Some(65)), "01:05");
        assert_eq!(format_duration(Some(3665)), "1:01:05");
        assert_eq!(format_duration(None), "--:--");
        assert!(format_size(2 * 1024 * 1024).starts_with("2.0 MB"));
    }
}

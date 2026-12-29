use crate::bundled::BundledTools;
use crate::ytdlp;
use crate::ytdlp::{
    Checkpoint, CheckpointTrack, Downloader, JobControl, LogLevel, Mp3File, Track, TrackStatus,
    WorkerEvent,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Tabs,
    Wrap,
};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Single,
    Playlist,
    Library,
}

impl Tab {
    fn index(self) -> usize {
        match self {
            Tab::Single => 0,
            Tab::Playlist => 1,
            Tab::Library => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    None,
    SingleUrl,
    SingleDir,
    PlaylistUrl,
    PlaylistDir,
    LibrarySearch,
    LibraryDir,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub value: String,
    pub cursor: usize,
}

impl Field {
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.len();
        Self { value, cursor }
    }

    fn insert(&mut self, ch: char) {
        self.value.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.value[..self.cursor].chars().next_back().unwrap();
        self.cursor -= prev.len_utf8();
        self.value.remove(self.cursor);
    }

    fn delete(&mut self) {
        if self.cursor < self.value.len() {
            self.value.remove(self.cursor);
        }
    }

    fn move_left(&mut self) {
        if self.cursor > 0 {
            let prev = self.value[..self.cursor].chars().next_back().unwrap();
            self.cursor -= prev.len_utf8();
        }
    }

    fn move_right(&mut self) {
        if self.cursor < self.value.len() {
            let next = self.value[self.cursor..].chars().next().unwrap();
            self.cursor += next.len_utf8();
        }
    }

    fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    pub fn trimmed(&self) -> String {
        self.value.trim().to_string()
    }
}

pub struct App {
    pub tab: Tab,
    pub focus: Focus,
    pub single_url: Field,
    pub playlist_url: Field,
    pub output_dir: Field,
    pub search: Field,
    pub tracks: Vec<Track>,
    pub playlist_source: String,
    pub table_state: TableState,
    pub library: Vec<Mp3File>,
    pub list_state: ListState,
    pub logs: Vec<(String, LogLevel)>,
    pub log_scroll: usize,
    pub auto_scroll: bool,
    pub status: String,
    pub status_level: LogLevel,
    pub busy: bool,
    pub job_label: String,
    pub progress: Option<f64>,
    pub job: JobControl,
    pub tx: Sender<WorkerEvent>,
    pub tools: BundledTools,
    pub downloader: Downloader,
    pub parallel_jobs: usize,
    pub auto_download_after_extract: bool,
    pub show_help: bool,
    pub confirm_quit: bool,
}

impl App {
    pub fn new(tx: Sender<WorkerEvent>, tools: BundledTools) -> Self {
        let config = ytdlp::load_config();
        let output_dir = config.output_dir.to_string_lossy().to_string();
        let downloader = if config.use_aria2 {
            Downloader::Aria2
        } else {
            Downloader::Native
        };
        let mut app = Self {
            tab: Tab::Single,
            focus: Focus::None,
            single_url: Field::new(""),
            playlist_url: Field::new(""),
            output_dir: Field::new(output_dir),
            search: Field::new(""),
            tracks: Vec::new(),
            playlist_source: String::new(),
            table_state: TableState::default(),
            library: Vec::new(),
            list_state: ListState::default(),
            logs: Vec::new(),
            log_scroll: 0,
            auto_scroll: true,
            status: "Ready".to_string(),
            status_level: LogLevel::Info,
            busy: false,
            job_label: String::new(),
            progress: None,
            job: JobControl::new(),
            tx,
            tools,
            downloader,
            parallel_jobs: config.parallel_jobs.clamp(1, 8),
            auto_download_after_extract: false,
            show_help: false,
            confirm_quit: false,
        };
        app.log("yt-dl-tui started. Press ? for help.".to_string(), LogLevel::Info);
        let yt_dlp_path = app.tools.yt_dlp.clone();
        match ytdlp::tool_status("yt-dlp", Some(&yt_dlp_path)) {
            Ok(version) => app.log(format!("yt-dlp (bundled): {version}"), LogLevel::Success),
            Err(err) => app.log(err, LogLevel::Error),
        }
        let ffmpeg_path = app.tools.ffmpeg.clone();
        match ytdlp::tool_status("ffmpeg", Some(&ffmpeg_path)) {
            Ok(version) => app.log(format!("ffmpeg (bundled): {version}"), LogLevel::Success),
            Err(err) => app.log(err, LogLevel::Error),
        }
        let aria2c_path = app.tools.aria2c.clone();
        match ytdlp::tool_status("aria2c", Some(&aria2c_path)) {
            Ok(version) => app.log(format!("aria2c (bundled): {version}"), LogLevel::Success),
            Err(err) => app.log(err, LogLevel::Error),
        }
        app.refresh_library();
        app.load_checkpoint();
        if !app.library.is_empty() {
            app.list_state.select(Some(0));
        }
        app
    }

    fn output_path(&self) -> PathBuf {
        PathBuf::from(self.output_dir.trimmed())
    }

    fn log(&mut self, text: impl Into<String>, level: LogLevel) {
        self.logs.push((text.into(), level));
        if self.logs.len() > 400 {
            self.logs.drain(0..self.logs.len() - 400);
        }
        if self.auto_scroll {
            self.log_scroll = self.logs.len().saturating_sub(1);
        }
    }

    fn set_status(&mut self, text: impl Into<String>, level: LogLevel) {
        self.status = text.into();
        self.status_level = level;
    }

    pub fn refresh_library(&mut self) {
        let dir = self.output_path();
        self.library = ytdlp::scan_library(&dir);
    }

    fn save_checkpoint(&self) {
        if self.tracks.is_empty() {
            return;
        }
        let tracks = self
            .tracks
            .iter()
            .map(|t| CheckpointTrack {
                title: t.title.clone(),
                url: t.url.clone(),
                channel: t.channel.clone(),
                duration: t.duration,
                status: t.status.label().to_string(),
                selected: t.selected,
            })
            .collect();
        ytdlp::save_checkpoint(&Checkpoint {
            source: self.playlist_source.clone(),
            output_dir: self.output_path(),
            tracks,
        });
    }

    fn load_checkpoint(&mut self) -> bool {
        let Some(checkpoint) = ytdlp::load_checkpoint() else {
            return false;
        };
        if checkpoint.tracks.is_empty() {
            return false;
        }
        let dir = self.output_path();
        let tracks: Vec<Track> = checkpoint
            .tracks
            .into_iter()
            .map(|t| {
                let exists = ytdlp::song_exists(&dir, &t.title);
                let mut status = TrackStatus::from_label(&t.status);
                if exists {
                    status = TrackStatus::Skipped;
                } else if status == TrackStatus::Done {
                    status = TrackStatus::Pending;
                }
                let selected = !exists && status != TrackStatus::Done;
                Track {
                    title: t.title,
                    url: t.url,
                    channel: t.channel,
                    duration: t.duration,
                    exists,
                    selected,
                    status,
                }
            })
            .collect();
        let pending = tracks.iter().filter(|t| t.selected).count();
        self.playlist_source = checkpoint.source;
        self.tracks = tracks;
        self.table_state = TableState::default();
        if !self.tracks.is_empty() {
            self.table_state.select(Some(0));
        }
        self.log(
            format!(
                "Saved playlist: {} ({} tracks, {} to download). Press r to resume.",
                self.playlist_source,
                self.tracks.len(),
                pending
            ),
            LogLevel::Info,
        );
        true
    }

    fn toggle_downloader(&mut self) {
        if self.busy {
            self.set_status("Stop the current job before changing the downloader", LogLevel::Warn);
            return;
        }
        self.downloader = match self.downloader {
            Downloader::Native => Downloader::Aria2,
            Downloader::Aria2 => Downloader::Native,
        };
        ytdlp::save_config(&self.output_path(), self.downloader == Downloader::Aria2, self.parallel_jobs);
        let message = format!("Downloader: {}", self.downloader.label());
        self.set_status(message.clone(), LogLevel::Success);
        self.log(message, LogLevel::Info);
    }

    fn resume_playlist(&mut self) {
        if self.busy {
            self.set_status("A job is already running", LogLevel::Warn);
            return;
        }
        if self.tracks.is_empty() && !self.load_checkpoint() {
            self.set_status("No saved playlist; press e after entering a URL", LogLevel::Warn);
            return;
        }
        let dir = self.output_path();
        let mut pending = 0;
        for track in &mut self.tracks {
            track.exists = ytdlp::song_exists(&dir, &track.title);
            if track.status == TrackStatus::Done {
                track.status = TrackStatus::Pending;
            }
            track.selected = !track.exists && track.status != TrackStatus::Done;
            if track.selected {
                pending += 1;
            }
        }
        self.save_checkpoint();
        if pending == 0 {
            self.set_status("All saved tracks are complete", LogLevel::Success);
            return;
        }
        self.set_status(format!("Resuming {pending} unfinished tracks"), LogLevel::Info);
        self.start_playlist_download();
    }

    pub fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Log { text, level } => {
                self.log(text, level);
            }
            WorkerEvent::Progress { pct } => {
                self.progress = Some(pct.clamp(0.0, 100.0));
            }
            WorkerEvent::PlaylistLoaded { source, tracks } => {
                self.busy = false;
                self.job_label.clear();
                self.progress = None;
                self.playlist_source = source;
                self.tracks = tracks;
                self.table_state = TableState::default();
                if !self.tracks.is_empty() {
                    self.table_state.select(Some(0));
                }
                let selected = self.tracks.iter().filter(|t| t.selected).count();
                let exists = self.tracks.iter().filter(|t| t.exists).count();
                self.set_status(
                    format!(
                        "Loaded {} tracks: {} new, {} already in folder",
                        self.tracks.len(),
                        selected,
                        exists
                    ),
                    LogLevel::Success,
                );
                self.log(self.status.clone(), LogLevel::Success);
                self.refresh_library();
                self.save_checkpoint();
                if self.auto_download_after_extract {
                    self.auto_download_after_extract = false;
                    self.start_playlist_download();
                }
            }
            WorkerEvent::TrackStatus { index, status } => {
                if let Some(track) = self.tracks.get_mut(index) {
                    track.status = status;
                    self.save_checkpoint();
                }
            }
            WorkerEvent::TaskFinished { ok, message } => {
                self.busy = false;
                self.job_label.clear();
                self.progress = None;
                let level = if ok { LogLevel::Success } else { LogLevel::Error };
                self.set_status(message.clone(), level);
                self.log(message, level);
                self.refresh_library();
                self.save_checkpoint();
            }
        }
    }

    fn start_job(&mut self, label: impl Into<String>) {
        self.job.reset();
        self.busy = true;
        self.job_label = label.into();
        self.progress = None;
        self.auto_scroll = true;
    }

    fn start_single_download(&mut self) {
        if self.busy {
            self.set_status("A job is already running", LogLevel::Warn);
            return;
        }
        let url = self.single_url.trimmed();
        if url.is_empty() {
            self.set_status("Enter a video URL first (u)", LogLevel::Warn);
            return;
        }
        let dir = self.output_path();
        if let Err(err) = fs::create_dir_all(&dir) {
            self.set_status(format!("Cannot create output folder: {err}"), LogLevel::Error);
            return;
        }
        ytdlp::save_config(&dir, self.downloader == Downloader::Aria2, self.parallel_jobs);
        self.start_job(format!("Downloading audio: {url}"));
        self.log(format!("Starting download: {url}"), LogLevel::Info);
        let downloader = self.downloader;
        let tools = self.tools.clone();
        let job = self.job.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = ytdlp::download_track(&url, &dir, downloader, &tools, &job, &tx);
            let message = match result {
                Ok(true) => "Download completed".to_string(),
                Ok(false) if job.is_cancelled() => "Download cancelled".to_string(),
                Ok(false) => "Download failed; see activity log".to_string(),
                Err(ref err) => format!("Download error: {err}"),
            };
            let _ = tx.send(WorkerEvent::TaskFinished {
                ok: matches!(&result, Ok(true)),
                message,
            });
        });
    }

    fn start_extract_playlist(&mut self) {
        if self.busy {
            self.set_status("A job is already running", LogLevel::Warn);
            return;
        }
        let url = self.playlist_url.trimmed();
        if url.is_empty() {
            self.set_status("Enter a playlist URL first (u)", LogLevel::Warn);
            return;
        }
        let dir = self.output_path();
        if let Err(err) = fs::create_dir_all(&dir) {
            self.set_status(format!("Cannot create output folder: {err}"), LogLevel::Error);
            return;
        }
        ytdlp::save_config(&dir, self.downloader == Downloader::Aria2, self.parallel_jobs);
        self.start_job("Reading playlist".to_string());
        self.log(format!("Extracting playlist: {url}"), LogLevel::Info);
        let tools = self.tools.clone();
        let job = self.job.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = ytdlp::extract_playlist(&url, &dir, &tools, &job);
            match result {
                Ok(tracks) => {
                    let _ = tx.send(WorkerEvent::PlaylistLoaded {
                        source: url,
                        tracks,
                    });
                }
                Err(err) => {
                    let _ = tx.send(WorkerEvent::TaskFinished {
                        ok: false,
                        message: format!("Playlist extraction failed: {err}"),
                    });
                }
            }
        });
    }

    fn start_playlist_download(&mut self) {
        if self.busy {
            self.set_status("A job is already running", LogLevel::Warn);
            return;
        }
        let items: Vec<(usize, String, String)> = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.selected && !t.exists && t.status != TrackStatus::Done)
            .map(|(i, t)| (i, t.title.clone(), t.url.clone()))
            .collect();
        if items.is_empty() {
            let exists = self.tracks.iter().filter(|t| t.exists).count();
            if exists > 0 {
                self.set_status(format!("All {} tracks already exist in the folder", exists), LogLevel::Success);
            } else {
                self.set_status("Select tracks with Space first", LogLevel::Warn);
            }
            return;
        }
        let skipped = self.tracks.iter().filter(|t| t.exists).count();
        if skipped > 0 {
            self.log(format!("Skipping {skipped} existing tracks"), LogLevel::Info);
        }
        let dir = self.output_path();
        if let Err(err) = fs::create_dir_all(&dir) {
            self.set_status(format!("Cannot create output folder: {err}"), LogLevel::Error);
            return;
        }
        ytdlp::save_config(&dir, self.downloader == Downloader::Aria2, self.parallel_jobs);
        self.start_job(format!(
            "Downloading {} tracks ({} parallel)",
            items.len(),
            self.parallel_jobs
        ));
        let downloader = self.downloader;
        let tools = self.tools.clone();
        let concurrency = self.parallel_jobs;
        let job = self.job.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = ytdlp::download_playlist(
                items,
                &dir,
                downloader,
                &tools,
                concurrency,
                &job,
                &tx,
            );
            let message = match result {
                Ok((ok, failed)) if job.is_cancelled() => {
                    format!("Cancelled after {ok} downloaded, {failed} failed")
                }
                Ok((ok, 0)) => format!("Downloaded {ok} tracks"),
                Ok((ok, failed)) => format!("Downloaded {ok} tracks, {failed} failed"),
                Err(ref err) => format!("Playlist download error: {err}"),
            };
            let _ = tx.send(WorkerEvent::TaskFinished {
                ok: matches!(&result, Ok((_, 0))),
                message,
            });
        });
    }

    fn save_urls(&mut self) {
        let chosen: Vec<&Track> = self
            .tracks
            .iter()
            .filter(|t| t.selected && !t.exists)
            .collect();
        if chosen.is_empty() {
            self.set_status("No selected URLs to save", LogLevel::Warn);
            return;
        }
        let content: String = chosen
            .iter()
            .map(|t| format!("{}\n{}\n\n", t.title, t.url))
            .collect();
        match fs::write("playlist_urls.txt", content) {
            Ok(()) => self.set_status(
                format!("Saved {} URLs to playlist_urls.txt", chosen.len()),
                LogLevel::Success,
            ),
            Err(err) => self.set_status(format!("Cannot save URLs: {err}"), LogLevel::Error),
        }
    }

    fn commit_output_dir(&mut self) {
        let value = self.output_dir.trimmed();
        if value.is_empty() {
            self.output_dir = Field::new(ytdlp::default_output_dir().to_string_lossy());
        }
        ytdlp::save_config(&self.output_path(), self.downloader == Downloader::Aria2, self.parallel_jobs);
        self.refresh_library();
    }

    fn handle_editing(&mut self, key: KeyEvent) {
        let field = match self.focus {
            Focus::SingleUrl => &mut self.single_url,
            Focus::SingleDir | Focus::PlaylistDir | Focus::LibraryDir => &mut self.output_dir,
            Focus::PlaylistUrl => &mut self.playlist_url,
            Focus::LibrarySearch => &mut self.search,
            Focus::None => return,
        };
        let focus = self.focus;
        match key.code {
            KeyCode::Esc => {
                self.focus = Focus::None;
                if matches!(
                    focus,
                    Focus::SingleDir | Focus::PlaylistDir | Focus::LibraryDir
                ) {
                    self.commit_output_dir();
                }
            }
            KeyCode::Enter => {
                self.focus = Focus::None;
                match focus {
                    Focus::SingleUrl => self.start_single_download(),
                    Focus::PlaylistUrl => {
                        self.auto_download_after_extract = true;
                        self.start_extract_playlist();
                    }
                    Focus::SingleDir | Focus::PlaylistDir | Focus::LibraryDir => {
                        self.commit_output_dir()
                    }
                    Focus::LibrarySearch => {}
                    Focus::None => {}
                }
            }
            KeyCode::Backspace => field.backspace(),
            KeyCode::Delete => field.delete(),
            KeyCode::Left => field.move_left(),
            KeyCode::Right => field.move_right(),
            KeyCode::Home => field.cursor = 0,
            KeyCode::End => field.cursor = field.value.len(),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => field.clear(),
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => field.cursor = 0,
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                field.cursor = field.value.len()
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => field.insert(ch),
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if self.confirm_quit {
            return match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.job.request_cancel();
                    true
                }
                _ => {
                    self.confirm_quit = false;
                    false
                }
            };
        }
        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')) {
                self.show_help = false;
            }
            return false;
        }
        if self.focus != Focus::None {
            self.handle_editing(key);
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.job.request_cancel();
            return true;
        }
        match key.code {
            KeyCode::Char('q') => {
                if self.busy {
                    self.confirm_quit = true;
                    self.set_status("Download running. Press y to cancel and quit, n to stay", LogLevel::Warn);
                    false
                } else {
                    true
                }
            }
            KeyCode::Char('?') => {
                self.show_help = true;
                false
            }
            KeyCode::Tab => {
                let next = match self.tab {
                    Tab::Single => Tab::Playlist,
                    Tab::Playlist => Tab::Library,
                    Tab::Library => Tab::Single,
                };
                self.tab = next;
                false
            }
            KeyCode::BackTab => {
                let prev = match self.tab {
                    Tab::Single => Tab::Library,
                    Tab::Playlist => Tab::Single,
                    Tab::Library => Tab::Playlist,
                };
                self.tab = prev;
                false
            }
            KeyCode::Char('1') => {
                self.tab = Tab::Single;
                false
            }
            KeyCode::Char('2') => {
                self.tab = Tab::Playlist;
                false
            }
            KeyCode::Char('3') => {
                self.tab = Tab::Library;
                false
            }
            KeyCode::Char('c') => {
                if self.busy {
                    self.job.request_cancel();
                    self.set_status("Cancelling current job...", LogLevel::Warn);
                }
                false
            }
            KeyCode::Char('d') => {
                self.toggle_downloader();
                false
            }
            KeyCode::PageUp => {
                self.auto_scroll = false;
                self.log_scroll = self.log_scroll.saturating_sub(5);
                false
            }
            KeyCode::PageDown => {
                self.auto_scroll = false;
                self.log_scroll = (self.log_scroll + 5).min(self.logs.len().saturating_sub(1));
                false
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.auto_scroll = true;
                self.log_scroll = self.logs.len().saturating_sub(1);
                false
            }
            _ => match self.tab {
                Tab::Single => self.handle_single_key(key),
                Tab::Playlist => self.handle_playlist_key(key),
                Tab::Library => self.handle_library_key(key),
            },
        }
    }

    fn handle_single_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('u') => self.focus = Focus::SingleUrl,
            KeyCode::Char('o') => self.focus = Focus::SingleDir,
            KeyCode::Enter => self.start_single_download(),
            _ => {}
        }
        false
    }

    fn handle_playlist_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('u') => self.focus = Focus::PlaylistUrl,
            KeyCode::Char('o') => self.focus = Focus::PlaylistDir,
            KeyCode::Char('e') => {
                self.auto_download_after_extract = false;
                self.start_extract_playlist();
            }
            KeyCode::Char('g') => {
                self.auto_download_after_extract = true;
                self.start_extract_playlist();
            }
            KeyCode::Char('r') => self.resume_playlist(),
            KeyCode::Enter => self.start_playlist_download(),
            KeyCode::Char('s') => self.save_urls(),
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.tracks.is_empty() {
                    let next = self
                        .table_state
                        .selected()
                        .map(|i| (i + 1).min(self.tracks.len() - 1))
                        .unwrap_or(0);
                    self.table_state.select(Some(next));
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if !self.tracks.is_empty() {
                    let prev = self
                        .table_state
                        .selected()
                        .map(|i| i.saturating_sub(1))
                        .unwrap_or(0);
                    self.table_state.select(Some(prev));
                }
            }
            KeyCode::Char(' ') => {
                if let Some(index) = self.table_state.selected()
                    && let Some(track) = self.tracks.get_mut(index)
                    && !track.exists
                    && !self.busy
                {
                    track.selected = !track.selected;
                }
            }
            KeyCode::Char('a') => {
                for track in &mut self.tracks {
                    if !track.exists {
                        track.selected = true;
                    }
                }
            }
            KeyCode::Char('n') => {
                for track in &mut self.tracks {
                    track.selected = false;
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.parallel_jobs = (self.parallel_jobs + 1).min(6);
                ytdlp::save_config(
                    &self.output_path(),
                    self.downloader == Downloader::Aria2,
                    self.parallel_jobs,
                );
                self.set_status(format!("Parallel songs: {}", self.parallel_jobs), LogLevel::Info);
            }
            KeyCode::Char('-') => {
                self.parallel_jobs = self.parallel_jobs.saturating_sub(1).max(1);
                ytdlp::save_config(
                    &self.output_path(),
                    self.downloader == Downloader::Aria2,
                    self.parallel_jobs,
                );
                self.set_status(format!("Parallel songs: {}", self.parallel_jobs), LogLevel::Info);
            }
            _ => {}
        }
        false
    }

    fn handle_library_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('/') => self.focus = Focus::LibrarySearch,
            KeyCode::Char('o') => self.focus = Focus::LibraryDir,
            KeyCode::Char('r') => {
                self.refresh_library();
                self.set_status("Library refreshed", LogLevel::Info);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !self.library.is_empty() {
                    let next = self
                        .list_state
                        .selected()
                        .map(|i| (i + 1).min(self.library.len() - 1))
                        .unwrap_or(0);
                    self.list_state.select(Some(next));
                }
            }
            KeyCode::Char('k') | KeyCode::Up if !self.library.is_empty() => {
                let prev = self
                    .list_state
                    .selected()
                    .map(|i| i.saturating_sub(1))
                    .unwrap_or(0);
                self.list_state.select(Some(prev));
            }
            _ => {}
        }
        false
    }

    pub fn render(&mut self, frame: &mut Frame) {
        let chunks = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(7),
            Constraint::Length(7),
            Constraint::Length(2),
        ])
        .split(frame.area());
        let header = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(chunks[0]);
        self.render_header(frame, header[0], header[1]);
        self.render_main(frame, chunks[1]);
        self.render_logs(frame, chunks[2]);
        self.render_footer(frame, chunks[3]);
        if self.show_help {
            self.render_help(frame);
        }
    }

    fn render_header(&self, frame: &mut Frame, title_area: Rect, tabs_area: Rect) {
        let badge = if self.busy {
            match self.progress {
                Some(pct) => format!(" RUNNING {pct:.0}% | {} ", self.downloader.label()),
                None => format!(" RUNNING | {} ", self.downloader.label()),
            }
        } else {
            format!(" IDLE | {} ", self.downloader.label())
        };
        let badge_color = if self.busy { Color::Yellow } else { Color::Green };
        let line = Line::from(vec![
            Span::styled(
                " yt-dl-tui ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  YouTube audio to MP3 (yt-dlp + ffmpeg)", Style::default().fg(Color::DarkGray)),
            Span::styled(badge, Style::default().fg(badge_color).add_modifier(Modifier::BOLD)),
        ]);
        frame.render_widget(
            Paragraph::new(line).block(Block::default().borders(Borders::BOTTOM)),
            title_area,
        );
        let tabs = Tabs::new(["1 Single", "2 Playlist", "3 Library"])
            .select(self.tab.index())
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )
            .divider(" │ ");
        frame.render_widget(tabs, tabs_area);
    }

    fn render_input(&self, frame: &mut Frame, area: Rect, title: &str, field: &Field, active: bool) {
        let border_style = if active {
            Style::default().fg(Color::Yellow)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let width = inner.width as usize;
        let mut start = field.cursor.saturating_sub(width.saturating_sub(1));
        while start > 0 && !field.value.is_char_boundary(start) {
            start -= 1;
        }
        let visible = &field.value[start.min(field.value.len())..];
        let display = if visible.is_empty() {
            Line::from(Span::styled("...", Style::default().fg(Color::DarkGray)))
        } else {
            Line::from(Span::raw(visible))
        };
        frame.render_widget(Paragraph::new(display), inner);
        if active {
            let col = field.value[start..field.cursor]
                .chars()
                .count()
                .min(inner.width.saturating_sub(1) as usize) as u16;
            frame.set_cursor_position((inner.x + col, inner.y));
        }
    }

    fn render_main(&mut self, frame: &mut Frame, area: Rect) {
        match self.tab {
            Tab::Single => self.render_single(frame, area),
            Tab::Playlist => self.render_playlist(frame, area),
            Tab::Library => self.render_library(frame, area),
        }
    }

    fn render_single(&self, frame: &mut Frame, area: Rect) {
        let chunks = Layout::vertical([Constraint::Length(8), Constraint::Min(0)]).split(area);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Single Audio Download ");
        let inner = block.inner(chunks[0]);
        frame.render_widget(block, chunks[0]);
        let fields = Layout::vertical([Constraint::Length(3), Constraint::Length(3)]).split(inner);
        self.render_input(
            frame,
            fields[0],
            " Video URL [u] ",
            &self.single_url,
            self.focus == Focus::SingleUrl,
        );
        self.render_input(
            frame,
            fields[1],
            " Output folder [o] ",
            &self.output_dir,
            self.focus == Focus::SingleDir,
        );
        let items: Vec<ListItem> = self
            .library
            .iter()
            .take(30)
            .map(|f| ListItem::new(Line::from(f.name.clone())))
            .collect();
        let list = List::new(items).block(Block::default().borders(Borders::ALL).title(format!(
            " Output folder: {} MP3 files [Enter: download, c: cancel] ",
            self.library.len()
        )));
        frame.render_widget(list, chunks[1]);
    }

    fn render_playlist(&mut self, frame: &mut Frame, area: Rect) {
        let chunks = Layout::vertical([
            Constraint::Length(8),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Playlist Download ");
        let inner = block.inner(chunks[0]);
        frame.render_widget(block, chunks[0]);
        let fields = Layout::vertical([Constraint::Length(3), Constraint::Length(3)]).split(inner);
        self.render_input(
            frame,
            fields[0],
            " Playlist URL [u] ",
            &self.playlist_url,
            self.focus == Focus::PlaylistUrl,
        );
        self.render_input(
            frame,
            fields[1],
            " Output folder [o] ",
            &self.output_dir,
            self.focus == Focus::PlaylistDir,
        );

        let rows: Vec<Row> = self
            .tracks
            .iter()
            .map(|t| {
                let mark = if t.exists {
                    "-".to_string()
                } else if t.selected {
                    "[x]".to_string()
                } else {
                    "[ ]".to_string()
                };
                let status_color = match t.status {
                    TrackStatus::Done => Color::Green,
                    TrackStatus::Failed => Color::Red,
                    TrackStatus::Downloading => Color::Yellow,
                    TrackStatus::Skipped => Color::DarkGray,
                    TrackStatus::Pending => Color::Cyan,
                };
                Row::new(vec![
                    Cell::from(mark),
                    Cell::from(t.status.label()).style(Style::default().fg(status_color)),
                    Cell::from(t.title.clone()),
                    Cell::from(ytdlp::format_duration(t.duration)),
                    Cell::from(t.channel.clone()),
                ])
            })
            .collect();
        let widths = [
            Constraint::Length(4),
            Constraint::Length(10),
            Constraint::Min(12),
            Constraint::Length(8),
            Constraint::Percentage(22),
        ];
        let table = Table::new(rows, widths)
            .header(
                Row::new(["", "state", "title", "length", "channel"])
                    .style(Style::default().fg(Color::DarkGray)),
            )
            .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED))
            .block(Block::default().borders(Borders::ALL).title(format!(
                " {} [e: extract, Space: toggle, Enter: download, s: save URLs] ",
                self.playlist_source
            )));
        let mut state = self.table_state;
        frame.render_stateful_widget(table, chunks[1], &mut state);
        self.table_state = state;

        let selected = self.tracks.iter().filter(|t| t.selected).count();
        let exists = self.tracks.iter().filter(|t| t.exists).count();
        let summary = Line::from(format!(
            " {} tracks | {} selected | {} already in folder | {} parallel | {} ",
            self.tracks.len(),
            selected,
            exists,
            self.parallel_jobs,
            if self.busy { "busy" } else { "idle" }
        ))
        .style(Style::default().fg(Color::DarkGray));
        frame.render_widget(Paragraph::new(summary), chunks[2]);
    }

    fn visible_library(&self) -> Vec<(String, String)> {
        let query = self.search.trimmed().to_lowercase();
        self.library
            .iter()
            .filter(|f| query.is_empty() || f.name.to_lowercase().contains(&query))
            .map(|f| (f.name.clone(), ytdlp::format_size(f.size)))
            .collect()
    }

    fn render_library(&mut self, frame: &mut Frame, area: Rect) {
        let chunks = Layout::vertical([
            Constraint::Length(8),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Audio Library ");
        let inner = block.inner(chunks[0]);
        frame.render_widget(block, chunks[0]);
        let fields = Layout::vertical([Constraint::Length(3), Constraint::Length(3)]).split(inner);
        self.render_input(
            frame,
            fields[0],
            " Filter [/] ",
            &self.search,
            self.focus == Focus::LibrarySearch,
        );
        self.render_input(
            frame,
            fields[1],
            " Output folder [o] ",
            &self.output_dir,
            self.focus == Focus::LibraryDir,
        );

        let visible = self.visible_library();
        let items: Vec<ListItem> = visible
            .iter()
            .map(|(name, size)| {
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{name:<70}")),
                    Span::styled(size, Style::default().fg(Color::DarkGray)),
                ]))
            })
            .collect();
        let list = List::new(items)
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
            .block(Block::default().borders(Borders::ALL).title(" MP3 files [r: refresh] "));
        let mut state = self.list_state;
        frame.render_stateful_widget(list, chunks[1], &mut state);
        self.list_state = state;

        let summary = Line::from(format!(
            " {} files shown of {} | {} ",
            visible.len(),
            self.library.len(),
            self.output_dir.trimmed()
        ))
        .style(Style::default().fg(Color::DarkGray));
        frame.render_widget(Paragraph::new(summary), chunks[2]);
    }

    fn render_logs(&self, frame: &mut Frame, area: Rect) {
        let lines: Vec<Line> = self
            .logs
            .iter()
            .map(|(text, level)| {
                Line::from(Span::styled(
                    text.clone(),
                    Style::default().fg(level_color(*level)),
                ))
            })
            .collect();
        let paragraph = Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" Activity Log [PgUp/PgDn, G] "))
            .wrap(Wrap { trim: false });
        let mut scroll = if self.auto_scroll {
            self.logs
                .len()
                .saturating_sub(area.height.saturating_sub(2) as usize)
        } else {
            self.log_scroll
        };
        scroll = scroll.min(self.logs.len().saturating_sub(1));
        frame.render_widget(paragraph.scroll((scroll as u16, 0)), area);
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect) {
        let chunks = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
        let status = Line::from(Span::styled(
            format!(" {}", self.status),
            Style::default().fg(level_color(self.status_level)),
        ));
        frame.render_widget(Paragraph::new(status), chunks[0]);
        let hints = match self.tab {
            Tab::Single => " u: URL | o: folder | Enter: download | d: downloader | c: cancel | 1-3/Tab: tabs | ?: help | q: quit",
            Tab::Playlist => " u + Enter: auto download new | e: list only | r: resume | g: recheck + download | j/k + Space: select | a/n: all/none | +/-: parallel songs | Enter: download | s: save URLs | d: downloader | c: cancel | ?: help | q: quit",
            Tab::Library => " /: filter | o: folder | r: refresh | j/k: move | d: downloader | 1-3/Tab: tabs | ?: help | q: quit",
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(hints, Style::default().fg(Color::DarkGray)))),
            chunks[1],
        );
    }

    fn render_help(&self, frame: &mut Frame) {
        let area = frame.area();
        let width = (area.width * 70 / 100).max(40).min(area.width);
        let height = (area.height * 75 / 100).max(12).min(area.height);
        let rect = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, rect);
        let lines = vec![
            Line::from(Span::styled(
                " yt-dl-tui - keyboard shortcuts ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(" Global"),
            Line::from("   1 / 2 / 3 or Tab       Switch tab"),
            Line::from("   ?                      Show or hide help"),
            Line::from("   d                      Toggle aria2c / native downloader"),
            Line::from("   c                      Cancel running job"),
            Line::from("   PgUp / PgDn / G        Scroll activity log"),
            Line::from("   q or Ctrl+c            Quit"),
            Line::from(""),
            Line::from(" Single audio"),
            Line::from("   u                      Edit video URL"),
            Line::from("   o                      Edit output folder"),
            Line::from("   Enter                  Download MP3 (320 kbps, metadata, thumbnail)"),
            Line::from(""),
            Line::from(" Playlist"),
            Line::from("   u + Enter              Paste URL and download new tracks"),
            Line::from("   e                      Extract playlist entries only"),
            Line::from("   g                      Recheck folder and download new tracks"),
            Line::from("   r                      Resume unfinished tracks"),
            Line::from("   + / -                  Change parallel song count (1-6)"),
            Line::from("   j / k or Up / Down     Move cursor"),
            Line::from("   Space                  Toggle track"),
            Line::from("   a / n                  Select all / none"),
            Line::from("   Enter                  Download selected tracks"),
            Line::from("   s                      Save selected URLs to playlist_urls.txt"),
            Line::from(""),
            Line::from(" Library"),
            Line::from("   /                      Filter MP3 files"),
            Line::from("   o                      Edit output folder"),
            Line::from("   r                      Refresh file list"),
            Line::from(""),
            Line::from(" Input fields"),
            Line::from("   Enter                  Confirm and close"),
            Line::from("   Esc                    Close"),
            Line::from("   Ctrl+u                 Clear line"),
            Line::from(""),
            Line::from(" Interrupted files resume from .part and .aria2 files."),
            Line::from(""),
            Line::from(Span::styled(
                " Press Esc, ?, or q to close help ",
                Style::default().fg(Color::DarkGray),
            )),
        ];
        let help = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(" Help "),
        );
        frame.render_widget(help, rect);
    }
}

fn level_color(level: LogLevel) -> Color {
    match level {
        LogLevel::Info => Color::White,
        LogLevel::Success => Color::Green,
        LogLevel::Warn => Color::Yellow,
        LogLevel::Error => Color::Red,
    }
}

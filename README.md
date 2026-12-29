# YouTube audio downloader

This project downloads YouTube audio as MP3 files with `yt-dlp` and `ffmpeg`.

## Requirements

- Rust toolchain to build the TUI.
- Linux x86_64 to run the standalone binary.

`yt-dlp`, `ffmpeg`, and `aria2c` are embedded in the binary. You do not need to install them.
On first run, the TUI extracts them to `${XDG_CACHE_HOME:-~/.cache}/yt-dl-tui/bin`.

## Rust TUI

Build and run the TUI:

```sh
cargo run --release
```

Tabs:

- `1` Single: press `u` to enter a video URL, `o` to set the output folder, and `Enter` to download.
- `2` Playlist: press `u`, paste a playlist URL, and press `Enter`. The TUI skips songs already in the output folder and downloads the new ones. Press `e` to only list entries, `j`/`k` and `Space` to select tracks, `Enter` to download, `g` to recheck the folder and download new tracks, `r` to resume unfinished tracks, and `s` to save selected URLs to `playlist_urls.txt`.
- `3` Library: press `/` to filter MP3 files and `r` to refresh the list.

Press `?` for all keys. Press `d` to switch between the native downloader and `aria2c`. Press `+` or `-` on the Playlist tab to set parallel song downloads from 1 to 6. Press `c` to cancel a running job. Press `q` to quit.

Each download produces a 320 kbps MP3 file with metadata and an embedded thumbnail. The TUI skips tracks that already exist in the output folder. The output folder defaults to `~/Downloads/my_Audio`. The TUI stores the folder, downloader, and parallel song count in `~/.config/yt-dl-tui/config.json`.

## Continue after an interruption

The TUI passes `--continue` to `yt-dlp` and retries HTTP errors with a linear backoff. The default downloader is bundled `aria2c`, with four connections and retries without a try limit. Playlist downloads run three songs in parallel by default. Press `+` or `-` on the Playlist tab to change that count. Press `d` to use the native downloader. Interrupted files stay on disk as `.part` and `.aria2` files and resume on the next run.

Playlist state is saved in `~/.config/yt-dl-tui/checkpoint.json`. After a restart, press `r` on the Playlist tab to resume unfinished tracks. The TUI skips tracks whose MP3 file already exists.

## Bundled tools

The standalone binary embeds compressed copies of:

- `yt-dlp` 2026.12.12 (`yt-dlp_linux`, Unlicense)
- `ffmpeg` 7.0.2-static from johnvansickle.com (GPLv3)
- `aria2c` 1.37.0 (`aria2-x86_64-linux-musl_static.zip` from abcfy2/aria2-static-build, GPLv2)

Update the files in `assets/` to change versions.

## Python scripts

- `DownloadSingleAud.py`: downloads one video as MP3.
- `folder.py`: checks whether an MP3 file already exists in the output folder.
- `playlistUrl.py`: reads a playlist, skips existing songs, and downloads the new ones.

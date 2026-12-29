# BuzzerCut

**Watch the game. Keep the moments.**

Cross-platform desktop application for instant sports highlight extraction.

- Website: https://buzzercut.me/
- Repository: https://github.com/cortexuvula/buzzercut

## Branch status

This branch (`python-app`) is the **legacy Python desktop implementation** of
BuzzerCut, kept for reference and maintenance of the Python app.

The **current desktop release** is on the
[`main` branch](https://github.com/cortexuvula/buzzercut) (Tauri). Use `main`
for the shipping desktop app; this branch does not merge with or replace it.

## 🎯 Overview

BuzzerCut lets you play a video and save a clip (with configurable pre/post-event buffers) with a single keystroke — without re-encoding.

## 🚀 Features

- Instant clip saving with configurable buffers
- Keyboard-driven playback control
- No re-encoding (fast `ffmpeg` stream-copy)
- Cross-platform: Linux, Windows, macOS

## ⌨️ Keyboard Shortcuts

| Key | Action |
| :--- | :--- |
| **Space** | Play / Pause |
| **Left / Right** | Seek ±5s |
| **Shift + Left/Right** | Seek ±1s |
| **C** | Save clip |
| **O** | Open file |
| **Q** | Quit |

## 🛠 Development

Install in editable mode with dev dependencies:

```bash
pip install -e '.[dev]'
```

Run the app:

```bash
buzzer-cut
# or
python -m buzzer_cut
```

Run tests:

```bash
pytest
```

## ⚙️ Settings

Python-app settings are stored at `~/.config/buzzer-cut/config.json`. On first
load, if that file does not exist, the app reads existing settings from the
previous installation without modifying its configuration file. Saving from
this app writes only to the `buzzer-cut` path, keeping
Python-app data separate from the Tauri desktop app.

## ⚖️ License

MIT License

<p align="center">
  <img src="assets/logo-256.png" width="96" alt="Snipper logo">
</p>

<h1 align="center">Snipper</h1>

<p align="center">
  A light, fast screenshot and screen recording tool for Windows, written in Rust.<br>
  Press Print Screen, pick an area or a window, and it is copied, saved and ready.<br>
  Record the screen with or without sound, at 30 or 60 fps.
</p>

<p align="center">
  <img src="docs/images/snip.png" alt="Snipper's capture bar, with the window under the cursor highlighted">
</p>

## Why Snipper

- **Tiny.** One 500 KB exe, and an installer of about 830 KB. There is no browser engine, no .NET and no bundled ffmpeg.
- **Light.** About 3 MB of memory while it waits in the notification area, with no measurable CPU use.
- **Quick to record.** Recording starts about 130 ms after you pick an area. The recorder warms up while you are still choosing.
- **Efficient.** Frames stay on the graphics card and go to its hardware H.264 encoder when there is one.
- **Gives the memory back.** Recording runs in a helper process that ends when you stop. If the main app ever dies mid-recording, the helper still finishes the video.
- **Out of the way.** The recording bar, red frame and preview card never appear in your screenshots or videos.

<sub>Measured on a Windows 11 laptop with a 1920 × 1080 screen.</sub>

## Features

| | |
|---|---|
| **Screenshot** | Drag an area, click a window, or take the full screen. Copied to the clipboard and saved as PNG. |
| **Recording** | An area, a window's area or a full screen, as MP4 (H.264) at 30 or 60 fps, with the mouse pointer. |
| **Sound** | Separate switches for system audio and microphone: record either, both or neither. The last choice is remembered. |
| **Preview** | A small card after each capture: open it, show it in its folder, or delete it to the Recycle Bin. |
| **Shortcuts** | Click a shortcut in Settings and press the new keys. Clashes with Windows or other apps are caught. |
| **Print Screen** | Works even when Windows reserves the key for its own Snipping Tool. Windows gets it back when Snipper closes. |
| **Animations** | Short fades and slides, with their own off switch. |
| **Command line** | Take screenshots and recordings from scripts. |

## Screenshots

| Snip an area | Choose what to record |
|---|---|
| ![Dragging out an area to capture](docs/images/area.png) | ![Recording bar with system audio and microphone switches](docs/images/record.png) |

| Recording | Preview card |
|---|---|
| ![Red frame and recording bar with a timer and Stop button](docs/images/recording.png) | ![Preview card with Open, Folder and Delete](docs/images/preview.png) |

<p align="center">
  <img src="docs/images/settings.png" width="480" alt="Settings popup with shortcuts, frame rate, animations and start with Windows">
</p>

## Install

1. Download `SnipperSetup.exe` from the [latest release](../../releases/latest), or [build it yourself](#build-from-source).
2. Run it and choose **Install**. It installs for your account only, in `%LOCALAPPDATA%\Programs\Snipper`, and needs no administrator rights.
3. Press **Print Screen**.

The installer is not code-signed, so Windows may warn about an unknown publisher. To update, run the newer installer; your settings are kept.

To uninstall, use Settings > Apps > Installed apps > Snipper. Your screenshots and recordings stay.

**Requirements:** 64-bit Windows 10 version 2004 or later, or Windows 11. Developed and tested on Windows 11.

## Shortcuts

| Keys | Action |
|---|---|
| `Print Screen` or `Ctrl+Alt+S` | Take a screenshot |
| `Ctrl+Print Screen` | Screenshot the full screen |
| `Ctrl+Alt+R` | Start or stop recording |

While choosing what to capture:

| Keys | Action |
|---|---|
| `Tab` | Switch between screenshot and recording |
| `Enter` | Take the full screen |
| `Esc` or right-click | Cancel |

To change the first group, press the gear in the capture bar, or right-click the notification area icon and choose **Settings**.

## Where things are saved

| | |
|---|---|
| Screenshots | `Pictures\Snipper` |
| Recordings | `Videos\Snipper` |
| Settings | `%APPDATA%\Snipper\snipper.ini` |

## Command line

```powershell
snipper --shot out.png [x,y,w,h]
```

```powershell
snipper --record out.mp4 x,y,w,h|full seconds none|system|mic|both [30|60]
```

## Build from source

Requires Rust (stable) and the Visual Studio C++ build tools with a Windows SDK.

```powershell
.\build.ps1
```

This builds the app, then the installer with the app inside it, and writes `dist\SnipperSetup.exe`. The installer also takes `/S` (silent) and `/D=folder`.

```powershell
cargo test
```

| Path | What it does |
|---|---|
| `src/main.rs` | Notification area icon, shortcuts and commands |
| `src/overlay.rs` | The full-screen selection overlay |
| `src/recorder.rs` | Windows Graphics Capture, WASAPI sound and the Media Foundation MP4 writer |
| `src/panels.rs`, `src/settings.rs` | Recording bar, preview card and Settings |
| `src/prtsc.rs` | Catches Print Screen when Windows has reserved it |
| `installer/` | The single-file installer |
| `examples/inspect.rs` | Decodes a recording and reports its frames and sound |

## Acknowledgements

- [windows-rs](https://github.com/microsoft/windows-rs): Rust bindings for every Windows API used here.
- [embed-resource](https://github.com/nabijaczleweli/rust-embed-resource): puts the icons and manifest into the exe.
- [logo-design-skill](https://github.com/kaankiziltug/logo-design-skill): the process behind the Cut S logo.

## Licence

Snipper is released under the [MIT Licence](LICENSE).

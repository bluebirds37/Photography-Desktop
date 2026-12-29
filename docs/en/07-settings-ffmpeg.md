# 7. Settings and FFmpeg

**English** · [简体中文](../zh/07-settings-ffmpeg.md) · [Documentation home](README.md)

## 7.1 Global settings

Open Settings from the gear. Configure the agent endpoint, model and API key and test the connection. Search shortcuts by action, group or key, click a binding to record a new combination and save. Ctrl + / opens the overview directly.

## 7.2 Video components

Check the active build, source, executable path and installed versions. Windows offers downloads and archive installation. Progress appears in Settings and the status bar.

## 7.3 Component store

### Location

```text
<executable directory>/components/ffmpeg/
```

If the app directory is not writable (for example, installed in a read-only location), the store falls back to:

| Platform | Fallback path |
|----------|---------------|
| Windows | `%LOCALAPPDATA%\TimelapseAssistant\components` |
| macOS / Linux | When `%LOCALAPPDATA%` is unset, the system temporary directory: `<temp>/TimelapseAssistant/components` |

### Structure

```text
components/
  ffmpeg/
    versions.json
    <version>/
      ffmpeg(.exe)
      ffprobe(.exe)
      *.dll            # bundled with Windows builds
```

`versions.json` records:

- The selected version (or `system`);
- Every installed version's directory name, source and install time;
- Whether first-run auto-install has completed.

### Lookup order

1. The managed version selected in `versions.json`;
2. An executable pointed to by the `TIMELAPSE_FFMPEG` environment variable;
3. `ffmpeg` on the system `PATH`;
3. Common macOS paths: `/opt/homebrew/bin/ffmpeg`, `/usr/local/bin/ffmpeg`, `/usr/bin/ffmpeg`;
4. Common Windows install locations covered by the platform lookup.

The first usable executable wins.

## 7.4 Platform differences

On startup Windows tries the mirror and official source if FFmpeg is missing. A failed installation is retried on the next launch. macOS and Linux use the system build.

## 7.5 Actions

### Download latest

Downloads the official Windows essentials build and installs it into the store. Requires a network connection; on failure the current version is kept and the card reports the error.

### Install from archive

Choose a ZIP or TGZ:

1. Extract to a temporary directory;
2. Recursively locate `ffmpeg` / `ffmpeg.exe`;
3. Copy the executable and adjacent runtime libraries into `components/ffmpeg/<version>/`;
4. Parse the version and update the manifest.

Useful for offline machines or custom builds.

### Switch version

Each managed version has a **Use** action. Switching only changes the selection in `versions.json`; files are not moved. New renders use the new version; a render already running is unaffected.

### Uninstall a version

**Uninstall** removes the directory and the manifest entry. Removing the active version selects another available build.

## 7.6 CLI equivalents

Every Settings action is available in a terminal:

```bash
tlcore ffmpeg-status          # source, version, path, store, installed versions
tlcore ffmpeg-import          # import system FFmpeg
tlcore ffmpeg-install         # install from the mirror
tlcore ffmpeg-install-latest  # install the latest official build
tlcore ffmpeg-use <version>   # switch to a managed version
tlcore ffmpeg-system          # fall back to system FFmpeg
tlcore ffmpeg-uninstall <v>   # uninstall a managed version
```

Sample `ffmpeg-status` output:

```text
source: managed
version: 7.1
executable: /Applications/Timelapse Assistant.app/Contents/MacOS/components/ffmpeg/7.1/ffmpeg
store: /Applications/Timelapse Assistant.app/Contents/MacOS/components
installed managed versions: 1
  7.1 (official · 2026-10-29T15:02:11+08:00)
```

See [CLI and file formats](08-cli-and-files.md).

## 7.7 Troubleshooting

| Symptom | Likely cause | Fix |
|---------|--------------|-----|
| State stays **FFmpeg required** | No system FFmpeg and auto-install failed | Install FFmpeg and restart, or install from an archive |
| Download stalls | Network unreachable or mirror timeout | Retry later, or use **Install from archive** |
| Old version after switching | A render process still holds the old binary | Restart the app; check the selection in `versions.json` |
| Uninstall refuses | The version is active | Switch to another version first |
| macOS refuses to open the app | Gatekeeper blocks an unsigned build | Allow under Privacy & Security, or rebuild locally |
| Store not writable | App installed in a read-only location | The app falls back to the user data directory; or move the app somewhere writable |

> Deleting `versions.json` makes the app forget its selection but does not delete installed directories. The next launch re-detects and may rewrite the manifest.

---

[← Previous: Rendering and output](06-rendering.md) · [Next: CLI and file formats →](08-cli-and-files.md)

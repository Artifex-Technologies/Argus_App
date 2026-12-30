<p align="center"><img src="application/assets/icons/Argus-512.png" width="112" alt="Argus icon"></p>

<h1 align="center">Argus</h1>

<p align="center">The desktop console for the <a href="https://flipperzero.one/">Flipper Zero</a>: control it, back it up,<br>
and look through everything it has recorded.</p>

<p align="center">
  <a href="#download">Download</a> ·
  <a href="docs/FEATURES.md">Everything it does</a> ·
  <a href="docs/BUILDING.md">Build it</a> ·
  <a href="https://github.com/Artifex-Technologies/Argus_Firmware">The firmware</a>
</p>

<p align="center">
  <a href="https://github.com/Artifex-Technologies/Argus_App/actions/workflows/linux.yml"><img src="https://github.com/Artifex-Technologies/Argus_App/actions/workflows/linux.yml/badge.svg" alt="Linux build"></a>
  <a href="https://github.com/Artifex-Technologies/Argus_App/actions/workflows/argus-tools.yml"><img src="https://github.com/Artifex-Technologies/Argus_App/actions/workflows/argus-tools.yml/badge.svg" alt="argus-tools"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue.svg" alt="License"></a>
</p>

<p align="center"><img src="docs/screenshots/screen.png" width="860" alt="The screen of a connected Flipper, showing its main menu, with a keypad to control it beside it"></p>

Argus is a fork of [qFlipper](https://github.com/flipperdevices/qFlipper), the official desktop app, and keeps everything that does.
**It is for devices and systems you are allowed to test.**

> Argus is unofficial: not affiliated with, endorsed by, or supported by Flipper Devices Inc. Please report bugs here, not to them.

## What it does

- **Everything from qFlipper:** updates, repair, backups, the screen, and the files on the card.
- **Collects your captures** (NFC, RFID, Sub-GHz, infrared, iButton, Wi-Fi logs) in a library on the computer, without duplicates.
- **Opens them elsewhere:** exports to Wireshark, and reads `.nfc` and `.sub` files.
- **Shows what happens,** with a live console and a log that is kept.
- **Warns you** before official firmware replaces the one you installed.
- **Can be scripted** through a [local interface](docs/SARINA_API.md) with a token on every request.

## What it looks like

<p align="center"><img src="docs/screenshots/captures.png" width="860" alt="The capture library: a search for everything tagged home, with the details of an infrared remote"></p>
<p align="center"><sub>The library of captures, searched by a tag.</sub></p>

<p align="center"><img src="docs/screenshots/home.png" width="860" alt="The start page: the connected Flipper with its firmware, card, and radio versions, and the Install button"></p>
<p align="center"><sub>A connected Flipper.</sub></p>

The pictures show the new app, written in Rust (`argus-tools/crates/argus-app`). It has only read from a real Flipper so far, so **the
download below is still the Qt app**, and that is the one to use. How far the new one is: [the Rust port](docs/RUST_PORT.md).

## Download

From the [Releases page](https://github.com/Artifex-Technologies/Argus_App/releases), for Arch, CachyOS, and other Arch-based systems:

```sh
sudo pacman -S --needed qt6-base qt6-declarative qt6-svg qt6-5compat qt6-serialport libusb
tar xzf argus-app-*-linux-x86_64.tar.gz && cd argus-app-*-linux-x86_64
sh setup_rules.sh        # once: lets your account reach the Flipper; then plug it in again
./bin/qFlipper
```

Check the file against the `.sha256` beside it first (`sha256sum -c`). On other Linux systems,
[build it](docs/BUILDING.md); there are no builds for Windows and macOS yet.

## Good to know

- **Never run `qFlipper-cli` without arguments** while a Flipper is attached: that installs official firmware.
- *Update* installs official firmware. For Argus firmware, take *Install from file* with its `.tgz`.
- Argus does not update itself. A new version is a new download.
- Close Argus while you install apps from [lab.flipper.net](https://lab.flipper.net/apps): it holds the port.

## More

| | |
| --- | --- |
| How it is built inside | [Architecture](docs/ARCHITECTURE.md) |
| For other programs | [Contracts](docs/CONTRACTS.md) and the [control interface](docs/SARINA_API.md) |
| Known bugs | [In the feature list](docs/FEATURES.md#known-bugs) |
| Reporting a bug | [What to write down](.github/ISSUE_TEMPLATE/bug_report.md) |
| Working on it | [CLAUDE.md](CLAUDE.md): the overview and the rules |

<details>
<summary><b>The Artifex Ecosystem</b></summary>

| Repository | What it is |
| --- | --- |
| [Labyrinth_OS](https://github.com/Artifex-Technologies/Labyrinth_OS) | privacy- and security-first Linux distribution (CachyOS-based), made for gaming too |
| [LykanOS](https://github.com/Artifex-Technologies/LykanOS) | the security edition, built on the same desktop and tools |
| [Yggdrasil](https://github.com/Artifex-Technologies/Yggdrasil) | the desktop environment both systems use (panel, Settings, Agora, Minos, the compositor) |
| [Sarina](https://github.com/Artifex-Technologies/Sarina) | optional local AI assistant that runs on this computer |
| [Heimdall](https://github.com/Artifex-Technologies/Heimdall) | the security agent: watches the computer, its network and Sarina |
| [Limbo](https://github.com/Artifex-Technologies/Limbo) | disposable sandboxes for apps, Windows programs and untrusted files |
| [Kairos](https://github.com/Artifex-Technologies/Kairos) | frame generation for games (a Vulkan layer) |
| [Argus_App](https://github.com/Artifex-Technologies/Argus_App) | **this repository**: desktop console for the Flipper Zero (a qFlipper fork) |
| [Argus_Firmware](https://github.com/Artifex-Technologies/Argus_Firmware) | Flipper Zero firmware fork |
| [Daedalus_CAD](https://github.com/Artifex-Technologies/Daedalus_CAD) | 3D modelling and CAD (SketchUp-style) |
| [Icarus](https://github.com/Artifex-Technologies/Icarus) | vehicle diagnostics and tuning |

</details>

## Attribution

Argus_App is a fork of [qFlipper](https://github.com/flipperdevices/qFlipper) by Flipper Devices Inc. Full credit for the base application goes to the qFlipper authors; the Argus additions build on their work. Flipper Zero and qFlipper are names of Flipper Devices Inc., used here only to say what this project is based on and works with.

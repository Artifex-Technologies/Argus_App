# Building, running and testing Argus

The short version is the [README](../README.md).

## Build from source
### Cloning
Make sure to clone the project together with submodules: 
```sh
git clone https://github.com/Artifex-Technologies/Argus_App.git --recursive
```
(If you already cloned without `--recursive`, run `git submodule update --init --recursive`.)
### Windows

Build requirements:
- MS Visual Studio 2019 or newer
- Qt5 (MSVC build) >= 5.15.0 or Qt6 >= 6.3.0
- NSIS (to generate the installer)

Edit `build_windows.bat` to adjust to your build environment and then run:
```cmd
build_windows.bat
```

Note: STM32 Bootloader driver is not provided in this repository.

### Linux
#### Arch / CachyOS / Labyrinth OS (quickest path)
```sh
sudo pacman -S --needed qt6-base qt6-declarative qt6-svg qt6-5compat qt6-serialport qt6-tools libusb sqlite
git clone --recursive https://github.com/Artifex-Technologies/Argus_App.git
cd Argus_App && mkdir build && cd build
qmake6 ../qFlipper.pro CONFIG+=release
make -j$(nproc)
./qFlipper-cli chymaera selftest   # should print SELF-TEST PASSED
```
This produces `build/qFlipper` (GUI) and `build/qFlipper-cli` without installing anything. After creating a new version tag, run `make qmake_all` before `make`, or the binaries keep the old version string. Details and test results are in [LINUX_BUILD.md](LINUX_BUILD.md).

To build the release tarball the way CI does (build, self-test, package into `build-release/`):
```sh
.github/scripts/package_linux.sh build-release
```

#### Container build (any Linux with Docker or Podman)

The container is Arch Linux with Qt 6, the same route as above and as CI:
```sh
docker compose up -d                                   # or: podman compose up -d
docker compose exec dev .github/scripts/package_linux.sh build-release
```
Upstream's Ubuntu image (static Qt from an openSUSE repo, then an AppImage via `build_linux.sh`) stopped
working when that repo's key went away; `build_linux.sh` is kept for reference and needs `linuxdeploy` and
`linuxdeploy-plugin-qt` on `PATH`.

#### Standalone build
Build requirements:
- Qt5 >= 5.15.0 or Qt6 >= 6.3.0
- libusb >= 1.0.16
- zlib >= 1.2.0

Make sure to install the following Qt modules (the exact package names might differ slightly depending on your Linux distribution): 
```
base, tools, serialport, declarative,  wayland, [quickcontrols2, graphicaleffects] (Qt5 only), qt5-compat (Qt6 only)
```
Then run:
```sh
mkdir build && cd build
qmake ../qFlipper.pro PREFIX=/path/to/install/dir -spec linux-g++ CONFIG+=qtquickcompiler && 
make qmake_all && make && make install
```
**Caution:** `make install`ing to the system prefix is not recommended. Instead, use this method for building distro-specific packages. 
In this case, it is possible to disable the built-in application update feature by passing `DEFINES+=DISABLE_APPLICATION_UPDATES` to the `qmake` call.

### MacOS

Build requirements:

- Xcode or command line tools
- Qt6 6.3.1 static universal from [Flipper brew tap](https://github.com/flipperdevices/homebrew-flipper)
- libusb 1.0.24 universal from [Flipper brew tap](https://github.com/flipperdevices/homebrew-flipper)
- [dmgbuild](https://pypi.org/project/dmgbuild/) >= 1.5.2

If you want to sign binaries, set `SIGNING_KEY` environment variable:

	export SIGNING_KEY="Your Developer Key ID"

Building, signing and creating package:

	./build_mac.sh

Resulting image can be found in: `build_mac/qFlipper.dmg`

## Run

### Linux

Before the first run, let your user reach the Flipper. This installs udev rules for the Flipper's serial port, its DFU mode and the Wi-Fi devboard, and asks for your sudo password:
```sh
sh setup_rules.sh        # from the repo root; choose [I]nstall, then replug the Flipper
```

From a standalone build, run `build/qFlipper` directly. To get an **Argus** entry in the app menu that runs your build (rebuilds take effect at once, no sudo):
```sh
ln -sfn "$PWD/build/qFlipper"     ~/.local/bin/argus
(cd argus-tools && cargo build --release --locked -p argus-cli)
ln -sfn "$PWD/argus-tools/target/release/argus-cli" ~/.local/bin/argus-cli
install -Dm644 application/assets/icons/Argus-512.png ~/.local/share/icons/hicolor/512x512/apps/argus.png
cat > ~/.local/share/applications/argus.desktop <<EOF2
[Desktop Entry]
Type=Application
Name=Argus
GenericName=Flipper Zero operator console
Exec=$PWD/build/qFlipper
Icon=argus
StartupWMClass=qFlipper
Categories=Development;
Terminal=false
EOF2
```
On Labyrinth OS, the Yggdrasil panel reads the app list only when it starts, so restart it once to see the new entry: `systemctl --user restart 'app-yggdrasil\x2dpanel@autostart.service'`.

**Never run `qFlipper-cli` with no arguments while a Flipper is attached** unless you mean it: that performs a firmware update/repair (official firmware).

From an AppImage (if you built one with `build_linux.sh`):
```sh
./build/qFlipper-x86_64.AppImage
```

or just launch the file above from your favourite file manager.
You will likely need to set up udev rules in order to use qFlipper as a normal user:
```sh
./qFlipper-x86_64.AppImage rules install [/optional/path/to/rules/dir]
```

## Project structure
- `application` - The main graphical application, written mostly in QML.
- `cli` - The command line interface, provides nearly all main application's functionality.
- `backend` - The backend library, written in C++. Takes care of most of the logic.
- `dfu` - Low level library for accessing USB and DFU devices.
- `plugins` - Protobuf-based communication protocol support.
- `3rdparty` - Third-party libraries.
- `contrib` - Contributed packages and scripts.
- `driver-tool` - DFU driver installation tool for Windows (based on `libwdi`).
- `docker` - Build container (Arch Linux, Qt 6).
- `installer-assets` - Supplementary data for deployment.
- `docs` - Argus engineering docs (architecture, Sarina API, Linux build, the Rust port).

## How it is tested

Every push to `main` runs the `Linux build` workflow: it builds the app and runs its self-test, then
gives the C++ code and its Rust port the same input and compares their answers (the CLIs against a fake Flipper, the Sarina
API servers, the DfuSe and update parsers, the full repair). The Rust tools in `argus-tools/` have their own workflow
(formatting, clippy, `cargo test`). None of this needs a real Flipper; [RUST_PORT.md](RUST_PORT.md) says how each
part was checked.

Every push to `main` is built by GitHub Actions ([`linux.yml`](../.github/workflows/linux.yml)); the run's artifact
holds the same tarball for that commit.

## Versions

The app's version is its own `MAJOR.MINOR.PATCH`, the `VERSION` file at the top of this repository (releases are tagged `vX.Y.Z`). The window, `qFlipper-cli --version`, the log, the Chymaera API's `version` and `argus-tools version` all show it; [`qflipper_common.pri`](../qflipper_common.pri) and `argus-tools` read the file when they are built, and builds between releases are told apart by the commit in the log. Before 2026-11-11 the app was named `ARG-<upstream qFlipper>r<N>` (the last was `ARG-1.3.3r2`); [Argus_Firmware](https://github.com/Artifex-Technologies/Argus_Firmware) keeps that scheme (`ARG-1.5.1r2`). The qFlipper release this fork is based on (1.3.3, still upstream's latest) is `UPSTREAM_VERSION` there, updated by hand when we merge upstream.

## Version

`VERSION` is the Argus app's own version; its number goes up once a week if something in it changed. Its package, `argus-git` (the app and the firmware), is `VERSION-<build number>`. The firmware keeps its `ARG-<upstream>r<N>` names. How the numbers work and how to make a release: [Labyrinth_OS docs/VERSIONING.md](https://github.com/Artifex-Technologies/Labyrinth_OS/blob/main/docs/VERSIONING.md).

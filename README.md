# DroidDeck

A free, ad-free Android emulator manager for Windows that runs several phones at once, for gaming, app testing and everyday apps.

DroidDeck does not write its own hypervisor. It manages free, open engines underneath:

- **Google Android Emulator** (default): official images with Play Store, WHPX acceleration.
- **QEMU + BlissOS / Android-x86** (planned, M4): fully open, instant qcow2 clones.

Root access is a per-instance toggle. See [docs/PLAN.md](docs/PLAN.md) for the full plan and milestones.

## Status

- **M0 (done):** checks your PC (virtualization, Windows Hypervisor Platform, RAM, CPU, disk, Windows build), can turn on Windows Hypervisor Platform, and downloads the Android platform-tools and emulator straight from Google after you accept the SDK license. No Java or `sdkmanager` is needed.
- **M1 (done):** create, start, stop and delete several phones at once. Phones keep running when DroidDeck closes and are picked up again when it reopens.
- **M2 (done):** settings editor, clone, wipe data, launch options, APK install (file picker or drag and drop onto the window) and the per-phone root toggle (adb root on Google APIs images, Magisk on Google Play images).
- **M3 (in progress):** live phone screens inside the app (Screens tab) with touch, typing, navigation buttons and screenshots, using the [scrcpy](https://github.com/Genymobile/scrcpy) server (Apache-2.0) and the H.264 decoder built into Windows. Phones can start without their emulator window.

## Install

Download `DroidDeck-<version>-setup.exe` from [Releases](https://github.com/Galitube-Developement/DroidDeck/releases) and run it. It installs for your user only (no admin rights) to `%LOCALAPPDATA%\Programs\DroidDeck`. Windows 10 or 11, 64-bit.

The installer is not code-signed yet, so Windows SmartScreen may warn about it: choose **More info → Run anyway**. `SHA256SUMS.txt` in each release lets you check the download.

Uninstalling keeps your phones and the Android tools in `%LOCALAPPDATA%\DroidDeck`; delete that folder to remove them too.

Releases are built by GitHub Actions ([release.yml](.github/workflows/release.yml)) when a `v*` tag is pushed. To build the installer locally, install [Inno Setup 6](https://jrsoftware.org/isinfo.php), then:

```powershell
cargo build --release -p droiddeck
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" /DAppVersion=0.1.0 installer\droiddeck.iss
```

## Develop

Needs Rust with the MSVC toolchain. The UI is native Rust with [Slint](https://slint.dev) (Material 3 style); there is no web view or Node.js.

```powershell
cargo run -p droiddeck
```

Core logic lives in `core/` (`droiddeck-core`, plain Rust, tested without Windows). `app/` is the Slint app: `app/ui/app.slint` holds the screens and `app/src/main.rs` connects them to the core.

```powershell
cargo test -p droiddeck-core
```

To review the UI without clicking through it, a debug build can walk through the main screens and dialogs, save each as a BMP and quit:

```powershell
$env:DROIDDECK_SHOTS = "$env:TEMP\droiddeck-shots"; cargo run -p droiddeck
```

Data goes to `%LOCALAPPDATA%\DroidDeck` (`sdk\`, `avd\`, `instances\`, `downloads\`). DroidDeck uses its own SDK and AVD folders, so an Android Studio setup is left alone.

## License

GPL-3.0-or-later. Android SDK components are downloaded from Google on your PC under Google's license and are not redistributed.

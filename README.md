# DroidDeck

A free, ad-free Android emulator manager for Windows that runs several phones at once, for gaming, app testing and everyday apps.

DroidDeck does not write its own hypervisor. It manages free, open engines underneath:

- **Google Android Emulator** (default): official images with Play Store, WHPX acceleration.
- **QEMU + BlissOS / Android-x86** (planned, M4): fully open, instant qcow2 clones.

Root access is a per-instance toggle. See [docs/PLAN.md](docs/PLAN.md) for the full plan and milestones.

## Status

- **M0 (done):** checks your PC (virtualization, Windows Hypervisor Platform, RAM, CPU, disk, Windows build), can turn on Windows Hypervisor Platform, and downloads the Android platform-tools and emulator straight from Google after you accept the SDK license. No Java or `sdkmanager` is needed.
- **M1 (done):** create, start, stop and delete several phones at once. Phones keep running when DroidDeck closes and are picked up again when it reopens.
- **M2 (in progress):** settings editor, clone, APK install (file picker or drag and drop onto the window) and the per-phone root toggle (adb root on Google APIs images, Magisk on Google Play images).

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

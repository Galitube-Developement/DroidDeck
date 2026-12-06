# DroidDeck

A free, ad-free Android emulator manager for Windows that runs several phones at once, for gaming, app testing and everyday apps.

DroidDeck does not write its own hypervisor. It manages free, open engines underneath:

- **Google Android Emulator** (default): official images with Play Store, WHPX acceleration.
- **QEMU + BlissOS / Android-x86** (planned, M4): fully open, instant qcow2 clones.

Root access is a per-instance toggle. See [docs/PLAN.md](docs/PLAN.md) for the full plan and milestones.

## Status

**M0: scaffold and prerequisites.** The app checks your PC (virtualization, Windows Hypervisor Platform, RAM, CPU, disk, Windows build), can turn on Windows Hypervisor Platform, and downloads the Android platform-tools and emulator straight from Google, after you accept the SDK license. No Java or `sdkmanager` is needed.

## Develop

Needs Rust (MSVC toolchain), Node.js and the WebView2 runtime (built into Windows 11).

```powershell
npm install
npm run dev
```

Core logic lives in `core/` (`droiddeck-core`, plain Rust, tested without Windows); `src-tauri/` is a thin layer of Tauri commands; `ui/` is plain HTML/JS.

```powershell
cargo test -p droiddeck-core
```

Data goes to `%LOCALAPPDATA%\DroidDeck` (`sdk\`, `instances\`, `downloads\`).

## License

GPL-3.0-or-later. Android SDK components are downloaded from Google on your PC under Google's license and are not redistributed.

# Plan: "DroidDeck", a free, ad-free multi-instance Android emulator for Windows

## Context
Popular Android emulators (MuMu, LDPlayer, BlueStacks, Nox, MEmu) are either paid or full of ads and bloat. The user wants their own emulator that can run **several emulated phones**, for **gaming, app testing and development, and general apps**. Root access should be a **per-instance toggle in settings**.

How the existing emulators work:
| Product | Engine underneath | What they actually built |
|---|---|---|
| MuMu 12 | Custom hypervisor based on VirtualBox (Hyper-V compatible), x86_64 Android 12 | Multi-instance manager, key mapping, multi-sync, ARM translation |
| LDPlayer 9 | Modified VirtualBox, Android 9 x86 | Multi-instance manager, macros, key mapping |
| BlueStacks 5 | Own engine / Hyper-V, Android 9–13 | Multi-instance manager, key-mapping editor, "eco mode" |
| Google Android Emulator | QEMU (+ WHPX/AEHD on Windows), official images | Free and ad-free, but a developer UI and no gaming features |

**Takeaway:** nobody writes the CPU or GPU virtualization from scratch. The value is in the **manager app**. We build that with **Tauri (Rust + web UI)** on top of free, open engines, behind a switchable engine layer:
- **Engine A, Google Emulator** (default): official, stable, Play Store images, best compatibility with ARM apps.
- **Engine B, QEMU + BlissOS / Android-x86**: fully open and close to how MuMu and LDPlayer work. It gives cheap disk clones (qcow2 overlays) and more control.

## Architecture
```
Tauri app (Windows)
├─ UI (web: Svelte or React + TS)  — instance list, create wizard, settings, key-map editor, sync panel
└─ Rust core
   ├─ engine::Engine trait  { prepare, create, clone, start, stop, delete, status, adb_serial, set_root }
   │   ├─ engine/google.rs  — wraps sdkmanager / avdmanager / emulator.exe
   │   └─ engine/qemu.rs    — wraps qemu-system-x86_64 + qcow2 images
   ├─ instances.rs   — instance registry (JSON in %APPDATA%\DroidDeck\instances\<id>\config.json)
   ├─ adb.rs         — adb wrapper (install APK, push files, shell, getprop, root checks)
   ├─ display.rs     — scrcpy-server session per instance (video + control channel)
   ├─ input/keymap.rs— key/mouse → touch mapping profiles (per app package)
   ├─ input/sync.rs  — broadcast input to selected instances (multi-sync)
   ├─ root.rs        — root toggle logic per engine
   └─ prereq.rs      — checks: virtualization in BIOS, Windows Hypervisor Platform on, disk, RAM; downloads SDK/QEMU/images
```

### Engine A: Google Emulator
- Download `cmdline-tools`, then use `sdkmanager` to install `emulator`, `platform-tools` and the system images (`google_apis_playstore;x86_64` and `google_apis;x86_64`, API 30–35). Downloaded on the user's PC, never redistributed.
- Create an instance with `avdmanager create avd`, then patch `config.ini` (cores, RAM, resolution, DPI, GPU mode `host`).
- Start with `emulator -avd <id> -port <5554+2n> -gpu host -no-boot-anim [-no-window when embedded] [-grpc <port>]`.
- Acceleration: WHPX (Windows Hypervisor Platform), which also works alongside Hyper-V and WSL2.
- Clone: copy the AVD folder and rewrite its paths, or use a shared base with `-read-only` plus a per-instance userdata.

### Engine B: QEMU + BlissOS / Android-x86
- Each instance gets a qcow2 overlay on a shared base image (`qemu-img create -b base.qcow2`), so clones are instant and small.
- `qemu-system-x86_64 -accel whpx -m <ram> -smp <cores> -device virtio-gpu… -netdev user,hostfwd=tcp::<adbport>-:5555`, with ADB over TCP.
- ARM apps depend on the image shipping libndk_translation or Houdini (BlissOS does). GPU performance on Windows is weaker than Engine A, so this is documented as the "advanced/open" engine.

### Root toggle (per instance, in Settings)
- Engine A, **non-Play images** (`google_apis`): `adb root` works natively. The toggle controls whether the manager runs `adb root` and shows su-like access.
- Engine A, **Play Store images**: Magisk patching of `ramdisk.img`, the same approach as the open-source rootAVD script. We keep `ramdisk.img.stock` and `ramdisk.img.magisk` per instance, and the toggle swaps them on the next boot.
- Engine B: images patched with Magisk in the same way. The toggle swaps the boot ramdisk / initrd, or sets the root option on the kernel cmdline that BlissOS supports.
- The UI shows that the toggle applies on restart.

### Display, gaming and multi-instance
- **Phase 1**: each instance opens in its own native emulator or QEMU window.
- **Phase 2**: run instances headless and stream them through **scrcpy-server** (Apache-2.0) over ADB into our own window. This gives one uniform window for both engines, and the scrcpy control channel is what key mapping and multi-sync are built on.
- **Key mapping**: per-app JSON profiles (tap, hold, swipe, joystick/WASD, aim-with-mouse, macro). An overlay editor in the UI places the keys over the game screen.
- **Multi-sync**: mirror input from a "leader" window to the selected instances.
- **Instance manager**: create, clone, rename, delete, start/stop all, a per-instance RAM/CPU/FPS cap, arranged window layout, plus batch APK install.

### Everyday features
Drag-and-drop APK install (`adb install`), shared folder (`adb push`/`pull`), screenshots and recording (scrcpy), rotation, a fake GPS location (`adb emu geo fix` / mock), a custom device model (build.prop on rooted instances), and a direct ADB serial per instance for dev tools such as Android Studio.

## Milestones
1. **M0 Scaffold and prerequisites**: Tauri project, `prereq.rs` (virtualization check, WHPX feature check, a guide to enable it), and a downloader for the SDK pieces.
2. **M1 Engine A core**: `Engine` trait plus `google.rs`. Create, start, stop and delete several instances at once with unique ports. A basic instance list UI.
3. **M2 Instance features**: clone, settings editor (CPU, RAM, resolution, DPI, Android version), APK drag-and-drop, the **root toggle** for Engine A.
4. **M3 Embedded display**: a scrcpy-server session per instance in our window, screenshots, rotation.
5. **M4 Engine B**: `qemu.rs` with qcow2 overlays, ADB over TCP, and the root toggle. An engine dropdown in the create wizard.
6. **M5 Gaming**: key-mapping engine plus the overlay editor, multi-sync, macros, FPS caps.
7. **M6 Polish**: installer (MSI or NSIS around the Slint exe), auto-update from GitHub releases, themes.

> Update 2026-12: the UI moved from Tauri + web to native Rust with **Slint** (`material` style, Material 3 look). Everything runs inside one native window.

## Ideas borrowed from SimUtil
[SimUtil](https://github.com/dungngminh/simutil) (MIT, Flutter) manages emulators for developers. These ideas fit DroidDeck; all are drawn in our own Material 3 style, no code or assets are copied.

| Idea | DroidDeck version | Milestone |
| --- | --- | --- |
| Grid or spotlight layout | Running phones stream side by side; one large, the rest in a strip | M3 |
| Bundled scrcpy server | Ship `scrcpy-server` (Apache-2.0) inside the app, no separate install | M3 |
| Touch, swipe, nav buttons, typing on every stream | Back, home, recents, volume, rotate bar on each tile | M3 |
| Headless start | Per-phone option: no emulator window (`-no-window`), shown only in our grid | M3 |
| Launch options | Cold boot once, no audio (`-no-audio`), per phone | M2 |
| Wipe data | "Wipe data" action in the phone menu (keeps the phone, factory resets it) | M2 |
| Right-click menu per phone | All phone actions plus stream resolution, FPS and bit rate | M3 |
| Screenshot or record one phone or the whole grid | PNG via `screencap`, MP4 via scrcpy recording; grid via ffmpeg | M3 |
| Real phones over USB or Wi-Fi | List non-emulator adb devices; wireless ADB by pairing code or QR | M3 |
| Scenarios on many devices at once | Same steps (tap, swipe, press, wait) on several phones, all starting together; base for multi-sync | M5 |
| MCP server for AI agents | Loopback HTTP MCP: list, start, stop, tap, swipe, screenshot, install APK | M6 |
| Tray menu | Start or stop phones from the tray, app keeps running when closed | M6 |

## Project layout (new repo)
```
droiddeck/
  core/src/{lib.rs, engine/{mod.rs,google.rs,qemu.rs}, instances.rs, manager.rs, adb.rs, display.rs, root.rs, prereq.rs, sdk/, input/{keymap.rs,sync.rs}}
  app/  (native Slint UI: src/main.rs, ui/app.slint)
  docs/ (engine notes, root-toggle notes)
```

## Where it gets built and tested
- This cloud container runs Linux with no Windows hypervisor. Here I can write the code, the Rust unit tests (config parsing, port allocation, command building) and the UI, then push to a GitHub repo.
- The emulators themselves must run on the user's **Windows PC**: either attach the PC to this session through Remote Control, or the user clones and runs `cargo run -p droiddeck` locally.
- **Memory vault:** at the start of implementation, once the PC is attached, save this plan and the decisions (Tauri, both engines, root toggle) to `C:\Users\galit\Documents\Emerald Vaults\AIMemory`, following the vault's own conventions.

## Verification (per milestone)
- `cargo test` for the core logic (command building, config.ini patching, qcow2 overlay paths, keymap parsing).
- M1: create 3 instances in the UI, start all 3, and check that `adb devices` lists `emulator-5554/5556/5558` and each boots to the home screen.
- M2: clone an instance and confirm the clone boots with the same apps. Toggle root, restart, and check `adb shell su -c id` → `uid=0`, then toggle off → su missing.
- M3: the embedded window shows video and clicks reach the device.
- M4: create an Engine B instance, it boots BlissOS, and `adb connect 127.0.0.1:<port>` works.
- M5: map WASD in a test app, check that the touch events arrive, and that multi-sync mirrors a tap to 3 instances.

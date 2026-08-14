# Rustat

Rustat (Rust + stat) is a native, GPU-accelerated Linux system monitor built
with Rust, [GPUI](https://github.com/zed-industries/zed), and
[gpui-component](https://github.com/longbridge/gpui-component).

![Rustat dashboard](docs/rustat-dashboard.png)

## Highlights

- Live CPU, per-core, RAM, swap, network, disk, storage, temperature, and GPU
  metrics
- 60-second, 5-minute, and 30-minute rolling histories with pause/resume
- Linux PSI pressure graphs, threshold alerts, and a Resource Bottleneck Radar
  that explains likely CPU, memory, I/O, or GPU contention
- Bounded metric recording with CSV export
- Virtualized, sortable process table with saved column layouts, favorites,
  process-tree mode, lifecycle highlights, and detailed inspection/copy
- Structured process search such as `chrome cpu>20 ram>500 status:running`
- Network connections view with socket ownership where `/proc` permissions allow
- Safe, confirmed SIGTERM and separately confirmed SIGKILL actions
- System tray controls and a compact HUD (`Ctrl+Shift+H`)
- Optional FPS, average-frame-time, and p95 diagnostic overlay

## Run on Linux

Rustat needs a Vulkan-capable graphics driver and common X11/Wayland build
libraries. Debian/Ubuntu users can install them with:

```bash
sudo apt update
sudo apt install build-essential clang cmake pkg-config libfontconfig-dev \
  libwayland-dev libx11-xcb-dev libxcb1-dev libxkbcommon-x11-dev libvulkan1
```

Then run the pinned source build:

```bash
cargo run --locked
```

The first build is large because Rust keeps compiler artifacts in `target/`.
For the small, stripped executable used by releases:

```bash
cargo build --release --locked
./target/release/rustat
```

Prebuilt Linux x86_64 archives are available from
[GitHub Releases](https://github.com/salman0ansari/rustat/releases). The tray
uses StatusNotifierItem support; some desktops require a tray extension.

## Controls

| Action | Shortcut |
| --- | --- |
| Search processes | `Ctrl+F` |
| Pause chart history | `Ctrl+Space` |
| Toggle compact HUD | `Ctrl+Shift+H` |
| Open alerts | `Ctrl+Shift+A` |
| Start/stop recording | `Ctrl+R` |
| Open settings | `Ctrl+,` |

Use the title-bar range control to cycle between 60s, 5m, and 30m histories.
Settings stores process columns, favorites, and the developer overlay under the
standard XDG config directory.

Process CPU follows Linux `top` semantics: 100% equals one fully occupied
logical core, so a multithreaded process may exceed 100%. Overall CPU remains
normalized to 0–100%.

## Architecture and safety

`src/state.rs` owns collection, snapshots, histories, filtering, sorting, and
process signaling. Linux-specific collectors live in `src/network.rs`,
`src/psi.rs`, and `src/hardware.rs`; alerting/recording and bottleneck analysis
are isolated in `src/recording.rs` and `src/radar.rs`. GPUI views live under
`src/ui/`, while `src/desktop.rs` owns tray/HUD integration.

Metrics refresh every second; heavier process and hardware data refresh every
two seconds, and sockets every four seconds. Blocking collection and signals
run off the UI thread.

Before sending a signal, Rustat revalidates both PID and Linux start time to
prevent PID-reuse mistakes. It disables its own action and surfaces permission,
unsupported-signal, exited-process, and reused-PID failures inline without
elevation or panics.

## Verify

```bash
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo check --locked
```

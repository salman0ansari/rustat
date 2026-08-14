# Rustat

Rustat (Rust + stat) is a real-time Linux system monitor built in Rust with
[GPUI](https://github.com/zed-industries/zed) and
[gpui-component](https://github.com/longbridge/gpui-component). It presents CPU,
memory, swap, network, disk, sensor, GPU, and process activity in one native
GPU-accelerated dashboard.

![Rustat dashboard](docs/rustat-dashboard.png)

## Features

- Overall and per-core CPU usage with a rolling 60-second chart
- Used/total memory and swap with live percentage bars
- Aggregate non-loopback download and upload rates with a two-series chart
- Aggregate disk read/write throughput, a 60-second chart, and mounted-storage
  capacity
- Linux PSI pressure monitoring for CPU, memory, and I/O, including a shared
  60-second graph of `avg10` stalled-time percentages
- Balanced and sensitive alert profiles with warning/critical thresholds,
  hysteresis, and a bounded transition history
- Pauseable chart history that keeps live values, alert evaluation, and
  recording active while the graphs are frozen
- Bounded metric-session recording with pause/resume controls and native CSV
  export on stop
- Linux temperature sensors and best-effort Intel, AMD, and NVIDIA GPU usage,
  temperature, and VRAM reporting
- Virtualized process table with name filtering and sortable PID, name, CPU,
  memory, and status columns
- Flat and hierarchical process-tree modes with ancestor-aware filtering
- Click-to-open process inspector with rolling CPU/RAM history, command,
  executable, user, parent, uptime, virtual memory, and per-process disk I/O
- Confirmed SIGTERM, followed by a separately confirmed SIGKILL option when a
  process remains alive for three seconds
- PID/start-time revalidation before every signal, inline errors, and protection
  against terminating Rustat itself
- Charcoal theme, rust-orange accent, X11 and Wayland support

## Linux prerequisites

Rustat is source-only and Linux-only for v1. Install a C/C++ build toolchain,
Clang, CMake, `pkg-config`, Fontconfig, Wayland, X11/XCB, xkbcommon-x11, and a
Vulkan loader/driver. For example:

```bash
# Debian / Ubuntu
sudo apt update
sudo apt install build-essential clang cmake pkg-config libfontconfig-dev \
  libwayland-dev libx11-xcb-dev libxcb1-dev libxkbcommon-x11-dev libvulkan1

# Fedora
sudo dnf install gcc gcc-c++ clang cmake pkgconf-pkg-config fontconfig-devel \
  wayland-devel libxcb-devel libxkbcommon-x11-devel vulkan-loader

# Arch Linux
sudo pacman -S --needed base-devel clang cmake pkgconf fontconfig wayland \
  libxcb libxkbcommon-x11 vulkan-icd-loader
```

A Vulkan-capable graphics driver and a running X11 or Wayland desktop session
are required. The pinned `rust-toolchain.toml` installs Rust 1.94.0 through
rustup when necessary. NVIDIA details use `nvidia-smi` when the proprietary
driver exposes it; Intel and AMD details are read from Linux sysfs. Missing
hardware interfaces are shown as unavailable and do not prevent Rustat from
running.

## Run

```bash
cargo run --locked
```

The initial GPUI build is substantial. Subsequent builds are incremental.
`target/debug/rustat` is a development executable; build the size-optimized,
stripped distribution binary with:

```bash
cargo build --release --locked
```

The deployable executable is then available at `target/release/rustat`.

### Live controls

- **Pause / Resume** freezes or resumes all rolling graph histories.
- **Alerts** opens threshold presets and recent warning, escalation,
  de-escalation, and recovery events.
- **Record** starts a bounded in-memory session; **Pause rec** temporarily
  suspends capture, and **Stop & save** opens a native CSV save dialog.
- `Ctrl+Space` toggles graph history, `Ctrl+R` starts/stops recording,
  `Ctrl+Shift+A` opens alerts, and `Ctrl+F` focuses process search.

Recording does not write continuously to disk. Rustat retains up to 86,400
one-second samples in memory (about 24 hours), reports dropped samples if that
limit is exceeded, and writes the CSV only after you choose **Stop & save**.

Process CPU uses Linux `top` semantics: 100% is one fully occupied logical
core. A multithreaded process can therefore exceed 100% (for example, 211%
means roughly 2.11 cores). The overall CPU card remains normalized to 0–100%.

## Download and run a GitHub release

Set the release version you want, download its archive and checksum, verify it,
then extract and run Rustat:

```bash
version=v0.1.0
base_url="https://github.com/salman0ansari/rustat/releases/download/${version}"
archive="rustat-${version}-x86_64-unknown-linux-gnu.tar.gz"

curl -LO "${base_url}/${archive}"
curl -LO "${base_url}/${archive}.sha256"
sha256sum -c "${archive}.sha256"
tar -xzf "${archive}"
./rustat
```

The same Linux runtime prerequisites described above still apply.

## Publish a future release

The `.github/workflows/release.yml` workflow runs **only** when a tag beginning
with `v` is pushed. It accepts semantic versions such as `v0.1.0` and
`v0.2.0-beta.1`. Ordinary pushes to `main` do not run the release workflow.

After committing your release changes, publish them and create an annotated
tag:

```bash
git switch main
git pull --ff-only
git push origin main

git tag -a v0.1.0 -m "Rustat v0.1.0"
git push origin v0.1.0
```

Replace `v0.1.0` with the new version each time. Pushing the tag makes GitHub
Actions verify the code, build the stripped Linux release, create a `.tar.gz`
and SHA-256 checksum, and publish both under the repository’s **Releases**
section. The release description lists every commit between the previous tag
and the new tag, with links to each commit and a full comparison link.

## Architecture

- `src/main.rs` configures GPUI, the application window, key bindings, and the
  shared dark theme.
- `src/state.rs` owns immutable snapshots, history buffers, sorting/filtering,
  the background `sysinfo` collector, and the isolated process-signal boundary.
- `src/hardware.rs` contains best-effort Linux GPU discovery and parsers without
  making hardware-specific tools mandatory.
- `src/psi.rs` parses Linux `/proc/pressure` counters and degrades cleanly on
  kernels where PSI is unavailable.
- `src/recording.rs` owns alert thresholds and hysteresis, transition events,
  bounded recording state, and CSV serialization.
- `src/ui/dashboard.rs` schedules one-second background polls and renders the
  metric cards, pressure graph, recording and alert controls, hardware row,
  process inspector, search field, and main layout.
- `src/ui/processes.rs` implements the virtual table delegate, sorting, process
  actions, confirmations, and asynchronous signal results.

The collector primes CPU, network, and disk counters before publishing data.
Metrics are sampled every second, while the heavier process and GPU refreshes
run every two seconds. Network, disk, and per-process I/O rates use byte deltas
divided by the actual elapsed time.

## Kill safety

“End” first asks for confirmation and sends SIGTERM off the UI thread. Rustat
re-reads the process immediately before signaling and requires both PID and
Linux process start time to match the selected row, preventing a recycled PID
from targeting a different process. If the same process remains after three
seconds, “Force Kill” becomes available and requires a second confirmation
before SIGKILL.

Rustat does not elevate privileges. Permission failures, unsupported signals,
already-exited processes, and PID reuse are shown as dismissible inline
feedback. Its own process action is disabled.

## Dependency compatibility

All direct dependencies and git revisions are pinned, and `Cargo.lock` is
tracked. The originally evaluated gpui-component revision `7cf072b` depends on
a Zed GPUI revision that uses an unstable standard-library API and therefore
does not compile on stable Rust 1.94. Likewise, sysinfo 0.39.6 requires Rust
1.95. Rustat uses the stable-compatible gpui-component 0.5.1 / GPUI 0.2.2 pair
and sysinfo 0.38.0 instead; the application-level behavior remains the same.

## Checks

```bash
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo check --locked
```

For kill testing, use a disposable process owned by your account. Never test
termination against a process containing unsaved work.

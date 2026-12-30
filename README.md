# SpongeBob SquarePants Typing — Native macOS Recompiler (Universal 2)

A **Pure-Rust** PowerPC-to-native macOS recompilation engine & runtime for the 2004 Classic Mac Carbon game **SpongeBob SquarePants Typing**, running natively on both **Apple Silicon (`arm64`)** and **Intel (`x86_64`)** Macs on **macOS 12 Monterey and newer**.

> **Bring Your Own Disc:** This repository and its prebuilt GitHub Releases contain **zero copyrighted game assets, binaries, or lifted game code**. You must supply your own legitimately owned 2004 Mac CD-ROM, `.iso`/`.cdr`/`.toast`/`.dsk` disc image, or extracted `SpongeBob Typing` folder on first launch.

---

## Features

- **Universal 2 Native macOS App (`arm64` + `x86_64`, macOS 12+):** No Rosetta, no PowerPC emulator, no SheepShaver, and no third-party dependencies for end users.
- **In-App Cranelift PowerPC JIT Recompiler (`crates/ppc-jit`):** Translates the PowerPC G3/750 PEF executable (`SPT`) directly into native `arm64` / `x86_64` machine code on demand, paired with bit-exact native Rust sprite-blitting accelerators for ultra-low typing latency.
- **Built-In Classic Mac HFS Disc Extractor (`cmde-cli`):** Modern macOS (10.15 Catalina+) removed kernel mounting support for Classic HFS (`'BD'`) CDs. This app embeds [CMDE (`cmde-cli`)](https://github.com/cloudphrenia/CMDE) so first-run setup reads your physical CD or `.iso`/`.cdr` directly—preserving Data & Resource Forks—with a native macOS progress bar.
- **Metal GPU Upscaling Shaders:** Hardware-accelerated 4:3 Retina/Fullscreen display with three selectable filters (`⌘U` or **View** menu):
  - **Metal Cartoon HD** (16-tap Catmull-Rom bicubic + Contrast-Adaptive Sharpening)
  - **Metal Smooth Bicubic**
  - **Metal Sharp Pixel** (anti-shimmering subpixel area filter)
- **Full Audio, Video & Printing:**
  - Pure-Rust **Miles Sound System** mixer & **Bink v1 (`.bik`)** video/audio decoder synced to CoreAudio (`cpal`).
  - Native macOS **Print dialog (`NSPrintOperation`)** wired to the game's Carbon Printing Manager calls (certificates, progress reports, and typing tests).
  - Optional export of the original **`User's Guide.pdf`** from your disc during setup or anytime via **Help → Save User's Guide PDF…**.

---

## Installing from GitHub Releases (No Tools Needed)

1. Download **`SpongeBob-Typing-Recomp-Universal.dmg`** from the [Releases](../../releases) page.
2. Open the `.dmg` and drag **SpongeBob SquarePants Typing.app** into **Applications**.
3. **First-time Gatekeeper note (ad-hoc signed open-source build):**
   If macOS warns that the app is from an unidentified developer, clear the quarantine flag once in Terminal (or right-click → **Open** / allow in **System Settings → Privacy & Security**):
   ```bash
   xattr -cr "/Applications/SpongeBob SquarePants Typing.app"
   ```
4. Double-click **SpongeBob SquarePants Typing.app**:
   - Insert your original Mac CD-ROM (USB optical drive) **or** choose a `.iso` / `.cdr` / `.toast` / `.dsk` disc image **or** an already-extracted `SpongeBob Typing` folder.
   - Wait for the progress bar to copy `HD/`, `data/`, `SPT.rsrc`, and `User's Guide.pdf` into `~/Library/Application Support/SpongeBob SquarePants Typing/game-data/`.
   - Optionally save a copy of `User's Guide.pdf` anywhere on your Mac, then click **Launch Game**!
   - You only need to import once—subsequent launches boot straight into the game.

### Controls & Shortcuts
- `⌘U` — Cycle Metal upscale filter (or pick from the **View** menu; preference is saved automatically)
- `⌘F` — Toggle Fullscreen
- `⌘O` — Re-import from a different CD / ISO / folder (**App Menu → Import Game Disc / ISO…**)
- **Help → Save User's Guide PDF…** — Export `User's Guide.pdf` from your imported disc files anytime
- `⌘Q` — Quit

---

## Architecture

| Crate | Purpose |
| :--- | :--- |
| `crates/pef` | PowerPC Preferred Executable Format (PEF) parser, PIData unpacker, relocation applier, MacsBug traceback symbolizer, and Classic Mac Resource Fork parser |
| `crates/ppc-runtime` | `#[repr(C)]` 32-bit PowerPC G3/750 CPU state, big-endian virtual memory + Mac Handle manager, shared instruction decoder, and JIT ABI trampolines |
| `crates/ppc-jit` | On-demand PowerPC → native `x86_64`/`arm64` JIT compiler powered by Cranelift |
| `crates/ppc-lifter` | Ahead-of-time PowerPC → Rust static lifter (optional offline analysis & parity testing) |
| `crates/carbon-shim` | Pure-Rust Classic Mac CarbonLib (Memory, File Manager, Resource Manager, QuickDraw, Fonts, Events, Printing Manager), Miles Sound System, Bink Video, and HLE RLE sprite blitters |
| `crates/spt-app` | Universal 2 macOS native frontend (`winit`, Metal GPU shaders, CoreAudio, AppKit menu bar, `NSPrintOperation`, and first-run CMDE importer) |
| `crates/spt-runner` | Headless CLI test runner for deterministic frame dumps and parity verification |

---

## Building from Source

### Prerequisites
- macOS with Xcode Command Line Tools
- Rust (`rustup`) with both macOS targets installed:
  ```bash
  rustup target add x86_64-apple-darwin aarch64-apple-darwin
  ```
- Universal 2 `cmde-cli` binary from [cloudphrenia/CMDE](https://github.com/cloudphrenia/CMDE) placed at `vendor/cmde-cli` (or passed via `--cmde-cli=/path/to/cmde-cli`).

### Run Tests
```bash
cargo test --workspace
```

### Build the Distributable Universal 2 `.app` and `.dmg`
```bash
./scripts/build_distributable_app.sh --cmde-cli=/path/to/cmde-cli
```
Outputs are written to `dist/github-release/`:
- `SpongeBob SquarePants Typing.app`
- `SpongeBob-Typing-Recomp-Universal.dmg`
- `SpongeBob-Typing-Recomp-Universal.dmg.sha256`

---

## Legal & Disclaimer

This is an unofficial, non-commercial, fan-made open-source preservation project. It is not affiliated with, endorsed by, or sponsored by Nickelodeon, Paramount Global, Viacom International Inc., Riverdeep Interactive Learning, or The Learning Company. All original game trademarks, characters, artwork, audio, scripts, and executables remain the property of their respective owners and are **not** distributed with this software.

Original code in this repository and prebuilt binary releases are licensed under the [GNU General Public License v3.0 or later (GPL-3.0-or-later)](LICENSE).

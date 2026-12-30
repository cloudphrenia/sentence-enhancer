# SpongeBob SquarePants Typing — Native macOS Recomp

***Human Planned; AI Executed***

The first of several educational games I want to recomp with Gemini for my macs. I was "too old" to play this when it first came out, but I still find these classic educational games to be a great source of typing practice. The project is a PowerPC-to-universal (`apple silicon` + `intel`) app written in Rust, for macOS Monterey and newer. 

**I have personally tested the installed and the game on the following:** *a 2012 Macbook Pro (i7 w/GT650), a 2013 Mac Pro (12-core D700), a 2020 Macbook Air M1 (8GB), and a 2024 Mac Mini M4 (16GB).*  The game runs great on my apple silicon macs, but it seems like there's a hint of lag at times on my intel macs.

## Features

- **Built-In Classic Mac Disc Extractor (CMDE):** The installer reads your physical CD or game files directly, despite macOS's lack of support for HFS-formatted CDs.
- **Metal GPU Upscaling Shaders:** Hardware-accelerated 4:3 Retina/Fullscreen display
- **Native macOS Print dialog** wired to the game's printing service allows players to print certificates, progress reports, and typing tests.
- **Universal 2 Native macOS App (`arm64` + `x86_64`, macOS 12+):** No Rosetta, no PowerPC emulator, no SheepShaver, and no third-party dependencies.

## Screenshots

<img width="1032" height="604" alt="Screenshot 2026-12-29 at 10 54 43 PM" src="https://github.com/user-attachments/assets/f1876345-84c8-4302-badb-e52f0a3616c3" />
<img width="757" height="326" alt="Screenshot 2026-12-29 at 10 54 53 PM" src="https://github.com/user-attachments/assets/633dd80d-63d9-415a-af39-7fcf4a0fd9e2" />
<img width="592" height="274" alt="Screenshot 2026-12-29 at 11 09 30 PM" src="https://github.com/user-attachments/assets/82979845-781d-490b-95c1-9705e157eb24" />
<img width="1136" height="912" alt="Screenshot 2026-12-29 at 11 01 22 PM" src="https://github.com/user-attachments/assets/7f72e35d-9a4b-479e-ad08-e8437aa1f7a2" />
<img width="1136" height="912" alt="Screenshot 2026-12-29 at 11 01 28 PM" src="https://github.com/user-attachments/assets/c9c938e5-162f-4e69-87bd-87c0dcf0ac99" />
<img width="1136" height="912" alt="Screenshot 2026-12-29 at 11 01 34 PM" src="https://github.com/user-attachments/assets/9a919257-4f0f-4a5a-9a9e-29a3ef7fc3c4" />
<img width="892" height="893" alt="Screenshot 2026-12-27 at 2 31 52 PM" src="https://github.com/user-attachments/assets/68d11f39-52f2-41a3-908a-2cc7c0efc97f" />
<img width="1136" height="912" alt="Screenshot 2026-12-29 at 11 01 43 PM" src="https://github.com/user-attachments/assets/8d4197ef-253b-4800-bef8-0e0db8c597f3" />
<img width="1920" height="1200" alt="Screenshot 2026-12-27 at 2 32 50 PM" src="https://github.com/user-attachments/assets/31ba1a5b-e95d-4c48-98d7-5f89dfdc3bbc" />
<img width="1920" height="1200" alt="Screenshot 2026-12-27 at 2 34 36 PM" src="https://github.com/user-attachments/assets/dba03633-f207-4a1d-a40e-9f28b4e06f9d" />


## Installing from GitHub Releases

1. Download **`SpongeBob-Typing-Recomp-Universal.dmg`** from the [Releases](../../releases) page.
2. Open the `.dmg` and drag **SpongeBob SquarePants Typing.app** into **Applications**.
3. If macOS warns that the app is from an unidentified developer, allow in **System Settings → Privacy & Security**
4. Double-click **SpongeBob SquarePants Typing.app**:
   - Insert your original Mac CD-ROM **or** choose a disc image **or** an already-extracted `SpongeBob Typing` folder with your game files.
     - *I own the physical CD and I tested the installer on each of my macs using both the CD and a copy of the CD saved to my computer.*
   - Wait for the progress bar to copy the game data, and `User's Guide.pdf` into `~/Library/Application Support/SpongeBob SquarePants Typing/game-data/`.
     - Optionally save a copy of `User's Guide.pdf` anywhere on your Mac
     - ***You only need to import the game files once!***
   - Click **Launch Game**!

## Under the Hood *(From Gemini)*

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

- **Architecture** *(From Gemini)*
  
  | Crate | Purpose |
  | :--- | :--- |
  | `crates/pef` | PowerPC Preferred Executable Format (PEF) parser, PIData unpacker, relocation applier, MacsBug traceback symbolizer, and Classic Mac Resource Fork parser |
  | `crates/ppc-runtime` | `#[repr(C)]` 32-bit PowerPC G3/750 CPU state, big-endian virtual memory + Mac Handle manager, shared instruction decoder, and JIT ABI trampolines |
  | `crates/ppc-jit` | On-demand PowerPC → native `x86_64`/`arm64` JIT compiler powered by Cranelift |
  | `crates/ppc-lifter` | Ahead-of-time PowerPC → Rust static lifter (optional offline analysis & parity testing) |
  | `crates/carbon-shim` | Pure-Rust Classic Mac CarbonLib (Memory, File Manager, Resource Manager, QuickDraw, Fonts, Events, Printing Manager), Miles Sound System, Bink Video, and HLE RLE sprite blitters |
  | `crates/spt-app` | Universal 2 macOS native frontend (`winit`, Metal GPU shaders, CoreAudio, AppKit menu bar, `NSPrintOperation`, and first-run CMDE importer) |
  | `crates/spt-runner` | Headless CLI test runner for deterministic frame dumps and parity verification |


## Legal & Disclaimer

This is an unofficial, non-commercial, fan-made open-source preservation project. It is not affiliated with, endorsed by, or sponsored by Nickelodeon, Paramount Global, Viacom International Inc., Riverdeep Interactive Learning, or The Learning Company. All original game trademarks, characters, artwork, audio, scripts, and executables remain the property of their respective owners and are **not** distributed with this software.

Original code in this repository and prebuilt binary releases are licensed under the [GNU General Public License v3.0 or later (GPL-3.0-or-later)](LICENSE).

> **Bring Your Own Disc:** This repository and its prebuilt GitHub Releases contain **zero copyrighted game assets, binaries, or lifted game code**. You must supply your own legitimately owned 2004 Mac CD-ROM, `.iso`/`.cdr`/`.toast`/`.dsk` disc image, or extracted `SpongeBob Typing` folder on first launch.

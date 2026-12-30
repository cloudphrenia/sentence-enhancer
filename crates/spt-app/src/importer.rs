//! Native macOS First-Run Disc / ISO / Folder Importer powered by the bundled
//! Universal `cmde-cli` (Classic Mac Disc Extractor) helper, with a native AppKit
//! progress bar window and optional User's Guide PDF export (`NSSavePanel`).
//!
//! Allows the GitHub-distributable `.app` to ship with ZERO copyrighted game assets:
//! on first launch, users supply their own original SpongeBob SquarePants Typing CD,
//! `.iso`/`.cdr`/`.toast`/`.dsk`/`.bin` image, or extracted folder, and `HD/` +
//! `data/` + `SPT.rsrc` (plus `User's Guide.pdf` if present) are imported once into
//! `Application Support`.

use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSAlertStyle,
    NSAlertThirdButtonReturn, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType,
    NSColor, NSFont, NSModalResponseOK, NSOpenPanel, NSProgressIndicator,
    NSProgressIndicatorBarStyle, NSSavePanel, NSTextField, NSWindow, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString, NSURL,
};
use pef::ResourceFork;

#[derive(Debug, Clone)]
pub struct OpticalDisc {
    pub bsd_name: String,
    pub raw_device: String,
    pub model: String,
    pub media_type: String,
    pub mounted: bool,
    pub volume_name: String,
}

impl OpticalDisc {
    pub fn display_label(&self) -> String {
        if !self.volume_name.is_empty() {
            format!("{} — {} ({})", self.volume_name, self.model, self.bsd_name)
        } else {
            format!("{} — {} ({})", self.media_type, self.model, self.bsd_name)
        }
    }
}

/// Thread-safe progress snapshot pushed by background import threads and rendered
/// on the main thread inside `ImportProgressWindow`.
#[derive(Debug, Clone)]
struct ProgressState {
    headline: String,
    detail: String,
    /// `Some(0.0..=100.0)` for determinate progress bar, `None` for indeterminate animated bar.
    percent: Option<f64>,
}

impl ProgressState {
    fn new(headline: impl Into<String>, detail: impl Into<String>, percent: Option<f64>) -> Self {
        Self {
            headline: headline.into(),
            detail: detail.into(),
            percent,
        }
    }
}

/// Native macOS progress bar window (`NSWindow` + `NSProgressIndicator` + status labels).
struct ImportProgressWindow {
    window: Retained<NSWindow>,
    headline_label: Retained<NSTextField>,
    detail_label: Retained<NSTextField>,
    bar: Retained<NSProgressIndicator>,
    was_indeterminate: bool,
}

impl ImportProgressWindow {
    fn new(mtm: MainThreadMarker, title: &str, headline: &str, detail: &str) -> Self {
        unsafe {
            let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(480.0, 134.0));
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                rect,
                NSWindowStyleMask::Titled,
                NSBackingStoreType::NSBackingStoreBuffered,
                false,
            );
            window.setTitle(&NSString::from_str(title));
            window.center();

            let headline_label =
                NSTextField::labelWithString(&NSString::from_str(headline), mtm);
            headline_label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
            headline_label.setFrame(NSRect::new(
                NSPoint::new(22.0, 92.0),
                NSSize::new(436.0, 22.0),
            ));

            let bar = NSProgressIndicator::initWithFrame(
                mtm.alloc(),
                NSRect::new(NSPoint::new(22.0, 56.0), NSSize::new(436.0, 20.0)),
            );
            bar.setStyle(NSProgressIndicatorBarStyle);
            bar.setMinValue(0.0);
            bar.setMaxValue(100.0);
            bar.setIndeterminate(false);
            bar.setDoubleValue(0.0);

            let detail_label = NSTextField::labelWithString(&NSString::from_str(detail), mtm);
            detail_label.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            detail_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
            detail_label.setFrame(NSRect::new(
                NSPoint::new(22.0, 22.0),
                NSSize::new(436.0, 22.0),
            ));

            if let Some(content) = window.contentView() {
                content.addSubview(&headline_label);
                content.addSubview(&bar);
                content.addSubview(&detail_label);
            }

            window.makeKeyAndOrderFront(None);

            Self {
                window,
                headline_label,
                detail_label,
                bar,
                was_indeterminate: false,
            }
        }
    }

    fn apply(&mut self, state: &ProgressState) {
        unsafe {
            self.headline_label
                .setStringValue(&NSString::from_str(&state.headline));
            self.detail_label
                .setStringValue(&NSString::from_str(&state.detail));
            match state.percent {
                Some(pct) => {
                    if self.was_indeterminate {
                        self.bar.stopAnimation(None);
                        self.bar.setIndeterminate(false);
                        self.was_indeterminate = false;
                    }
                    self.bar.setDoubleValue(pct.clamp(0.0, 100.0));
                }
                None => {
                    if !self.was_indeterminate {
                        self.bar.setIndeterminate(true);
                        self.bar.startAnimation(None);
                        self.was_indeterminate = true;
                    }
                }
            }
        }
    }

    fn close(self) {
        unsafe {
            if self.was_indeterminate {
                self.bar.stopAnimation(None);
            }
            self.window.orderOut(None);
        }
    }
}

/// Run a blocking import closure on a worker thread while driving the native macOS
/// progress bar window smoothly on the main thread (never freezing AppKit).
fn run_with_progress<T, F>(
    mtm: MainThreadMarker,
    window_title: &str,
    initial_headline: &str,
    initial_detail: &str,
    work: F,
) -> T
where
    T: Send + 'static,
    F: FnOnce(Arc<Mutex<ProgressState>>) -> T + Send + 'static,
{
    let state = Arc::new(Mutex::new(ProgressState::new(
        initial_headline,
        initial_detail,
        Some(0.0),
    )));
    let done = Arc::new(AtomicBool::new(false));
    let result_slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));

    let worker_state = state.clone();
    let worker_done = done.clone();
    let worker_res = result_slot.clone();

    let handle = thread::spawn(move || {
        let out = work(worker_state);
        if let Ok(mut slot) = worker_res.lock() {
            *slot = Some(out);
        }
        worker_done.store(true, Ordering::Release);
    });

    let mut win = ImportProgressWindow::new(mtm, window_title, initial_headline, initial_detail);
    let run_loop = unsafe { NSRunLoop::currentRunLoop() };

    while !done.load(Ordering::Acquire) {
        if let Ok(snap) = state.lock() {
            win.apply(&snap);
        }
        unsafe {
            let until = NSDate::dateWithTimeIntervalSinceNow(0.04);
            run_loop.runUntilDate(&until);
        }
    }

    // Show final 100% state briefly before closing
    if let Ok(snap) = state.lock() {
        win.apply(&snap);
    }
    unsafe {
        let until = NSDate::dateWithTimeIntervalSinceNow(0.05);
        run_loop.runUntilDate(&until);
    }
    win.close();

    let _ = handle.join();
    result_slot
        .lock()
        .ok()
        .and_then(|mut s| s.take())
        .expect("import worker did not produce a result")
}

fn set_progress(
    progress: &Arc<Mutex<ProgressState>>,
    headline: Option<&str>,
    detail: &str,
    percent: Option<f64>,
) {
    if let Ok(mut s) = progress.lock() {
        if let Some(h) = headline {
            s.headline.clear();
            s.headline.push_str(h);
        }
        s.detail.clear();
        s.detail.push_str(detail);
        s.percent = percent;
    }
}

fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
}

/// Destination inside `Application Support` where imported game assets are cached.
pub fn imported_game_dir(user_data_root: &Path) -> PathBuf {
    user_data_root.join("game-data")
}

/// Locate the bundled Universal `cmde-cli` helper inside `.app/Contents/Helpers/cmde-cli`.
pub fn find_cmde_cli() -> Option<PathBuf> {
    if let Ok(p) = env::var("SPT_CMDE_CLI") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(macos_dir) = exe.parent() {
            let sibling = macos_dir.join("cmde-cli");
            if sibling.is_file() {
                return Some(sibling);
            }
            if let Some(contents_dir) = macos_dir.parent() {
                let helper = contents_dir.join("Helpers").join("cmde-cli");
                if helper.is_file() {
                    return Some(helper);
                }
            }
            // Dev workspace fallback (`vendor/cmde-cli`)
            for anc in macos_dir.ancestors().take(5) {
                let candidate = anc.join("vendor").join("cmde-cli");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Locate the original `User's Guide.pdf` (case-insensitive) inside a game disc/imported root.
pub fn find_user_guide_pdf(root: &Path) -> Option<PathBuf> {
    let dirs = [
        root.to_path_buf(),
        root.join("HD"),
        root.join("HD").join("SpongeBob SquarePants Typing"),
    ];
    let mut fallback_pdf: Option<PathBuf> = None;
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".pdf") {
                if name.contains("guide") || name.contains("manual") {
                    return Some(p);
                }
                if fallback_pdf.is_none() {
                    fallback_pdf = Some(p);
                }
            }
        }
    }
    fallback_pdf
}

/// Check whether `dir` (or `dir/SpongeBob Typing`) contains a valid `SPT` PEF executable
/// and `data/main.rsc`. Returns the normalized root directory on success.
pub fn validate_game_root(dir: &Path) -> Result<PathBuf, String> {
    let candidates = [dir.to_path_buf(), dir.join("SpongeBob Typing")];
    for root in candidates {
        let spt = root
            .join("HD")
            .join("SpongeBob SquarePants Typing")
            .join("mac")
            .join("SPT");
        if !spt.is_file() {
            continue;
        }
        let header = fs::read(&spt)
            .map_err(|e| format!("Failed to read SPT executable at {}: {e}", spt.display()))?;
        if header.len() < 8 || &header[0..8] != b"Joy!peff" {
            return Err(format!(
                "Found SPT at {}, but it is not a valid Classic Mac PowerPC PEF executable.",
                spt.display()
            ));
        }
        let data_dir = root.join("data");
        if !data_dir.is_dir() {
            return Err(format!(
                "Found SPT executable, but the `data/` folder is missing in {}.",
                root.display()
            ));
        }
        let has_main_rsc = fs::read_dir(&data_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("main.rsc")
            });
        if !has_main_rsc {
            return Err(format!(
                "Found `data/` in {}, but `main.rsc` is missing.",
                root.display()
            ));
        }
        return Ok(root);
    }
    Err(format!(
        "Could not find `HD/SpongeBob SquarePants Typing/mac/SPT` and `data/main.rsc` inside {}.",
        dir.display()
    ))
}

/// Parse an AppleDouble (`._SPT`) sidecar file and return entry ID 2 (Resource Fork), if present.
pub fn extract_appledouble_rsrc(buf: &[u8]) -> Option<Vec<u8>> {
    if buf.len() < 26 {
        return None;
    }
    let magic = u32::from_be_bytes(buf[0..4].try_into().ok()?);
    if magic != 0x0005_1607 {
        return None;
    }
    let count = u16::from_be_bytes(buf[24..26].try_into().ok()?) as usize;
    for i in 0..count {
        let off = 26 + i * 12;
        if off + 12 > buf.len() {
            break;
        }
        let entry_id = u32::from_be_bytes(buf[off..off + 4].try_into().ok()?);
        let data_off = u32::from_be_bytes(buf[off + 4..off + 8].try_into().ok()?) as usize;
        let data_len = u32::from_be_bytes(buf[off + 8..off + 12].try_into().ok()?) as usize;
        if entry_id == 2 && data_len > 0 && data_off.saturating_add(data_len) <= buf.len() {
            return Some(buf[data_off..data_off + data_len].to_vec());
        }
    }
    None
}

/// Read `SPT`'s Classic Mac resource fork from live macOS xattr, `SPT.rsrc`, or AppleDouble `._SPT`.
pub fn read_spt_resource_fork_bytes(spt_path: &Path) -> Option<Vec<u8>> {
    if let Ok(b) = fs::read(spt_path.join("..namedfork/rsrc")) {
        if ResourceFork::parse(&b).is_ok() {
            return Some(b);
        }
    }
    let sidecar = spt_path.with_extension("rsrc");
    if let Ok(b) = fs::read(&sidecar) {
        if ResourceFork::parse(&b).is_ok() {
            return Some(b);
        }
    }
    if let Some(parent) = spt_path.parent() {
        let apple_double = parent.join("._SPT");
        if let Ok(raw) = fs::read(&apple_double) {
            if let Some(rsrc) = extract_appledouble_rsrc(&raw) {
                if ResourceFork::parse(&rsrc).is_ok() {
                    return Some(rsrc);
                }
            }
        }
    }
    None
}

/// Detect physical optical discs via bundled `cmde-cli drives`.
pub fn detect_optical_discs(cmde_cli: &Path) -> Vec<OpticalDisc> {
    let Ok(out) = Command::new(cmde_cli).arg("drives").output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut discs = Vec::new();
    for line in stdout.lines() {
        // Format: `disk4 (/dev/rdisk4) - Apple USB SuperDrive [CD-ROM] mounted=true kind=cd9660 name=SPONGEBOB`
        let line = line.trim();
        if line.is_empty() || line.starts_with("No optical") {
            continue;
        }
        let Some((left, rest)) = line.split_once(" (") else {
            continue;
        };
        let bsd_name = left.trim().to_string();
        let Some((raw_dev, after_paren)) = rest.split_once(") - ") else {
            continue;
        };
        let raw_device = raw_dev.trim().to_string();
        let Some((model_part, after_bracket)) = after_paren.split_once(" [") else {
            continue;
        };
        let model = model_part.trim().to_string();
        let Some((media_type, kv_part)) = after_bracket.split_once("] ") else {
            continue;
        };
        let mounted = kv_part.contains("mounted=true");
        let volume_name = kv_part
            .split_once("name=")
            .map(|(_, n)| n.trim().to_string())
            .unwrap_or_default();
        discs.push(OpticalDisc {
            bsd_name,
            raw_device,
            model,
            media_type: media_type.trim().to_string(),
            mounted,
            volume_name,
        });
    }
    discs
}

/// Check `/Volumes` for an already-mounted Mac HFS+ volume containing SpongeBob Typing.
fn detect_mounted_game_volume() -> Option<PathBuf> {
    let entries = fs::read_dir("/Volumes").ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && validate_game_root(&p).is_ok() {
            return Some(p);
        }
    }
    None
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn copy_file_chunked(
    src: &Path,
    dst: &Path,
    copied: &mut u64,
    total_bytes: u64,
    pct_start: f64,
    pct_end: f64,
    progress: &Arc<Mutex<ProgressState>>,
    last_update: &mut Instant,
) -> std::io::Result<()> {
    let mut reader = File::open(src)?;
    let mut writer = File::create(dst)?;
    let fname = src
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        *copied = copied.saturating_add(n as u64);
        if last_update.elapsed() >= Duration::from_millis(50) {
            *last_update = Instant::now();
            let frac = if total_bytes > 0 {
                (*copied as f64 / total_bytes as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let pct = pct_start + frac * (pct_end - pct_start);
            set_progress(
                progress,
                None,
                &format!(
                    "Copying {} / {} — {}",
                    format_mb(*copied),
                    format_mb(total_bytes),
                    fname
                ),
                Some(pct),
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_dir_with_progress(
    src: &Path,
    dst: &Path,
    copied: &mut u64,
    total_bytes: u64,
    pct_start: f64,
    pct_end: f64,
    progress: &Arc<Mutex<ProgressState>>,
    last_update: &mut Instant,
) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_with_progress(
                &src_path,
                &dst_path,
                copied,
                total_bytes,
                pct_start,
                pct_end,
                progress,
                last_update,
            )?;
        } else if file_type.is_file() {
            copy_file_chunked(
                &src_path,
                &dst_path,
                copied,
                total_bytes,
                pct_start,
                pct_end,
                progress,
                last_update,
            )?;
        }
    }
    Ok(())
}

/// Copy `HD/`, `data/`, portable `SPT.rsrc`, and `User's Guide.pdf` (if present) into `dest_dir`
/// while reporting live byte-accurate progress into `progress` across `[pct_start..pct_end]`.
fn import_from_folder_inner(
    src_dir: &Path,
    dest_dir: &Path,
    pct_start: f64,
    pct_end: f64,
    progress: &Arc<Mutex<ProgressState>>,
) -> Result<PathBuf, String> {
    set_progress(
        progress,
        Some("Validating game files…"),
        "Checking SPT executable and data/main.rsc…",
        Some(pct_start),
    );
    let valid_root = validate_game_root(src_dir)?;
    let src_spt = valid_root
        .join("HD")
        .join("SpongeBob SquarePants Typing")
        .join("mac")
        .join("SPT");
    let rsrc_bytes = read_spt_resource_fork_bytes(&src_spt);
    let guide_pdf = find_user_guide_pdf(&valid_root);

    let hd_src = valid_root.join("HD");
    let data_src = valid_root.join("data");
    let mut total_bytes = dir_size_bytes(&hd_src).saturating_add(dir_size_bytes(&data_src));
    if let Some(ref pdf) = guide_pdf {
        if let Ok(meta) = fs::metadata(pdf) {
            total_bytes = total_bytes.saturating_add(meta.len());
        }
    }

    let tmp_dir = dest_dir.with_extension("importing");
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Could not create staging directory {}: {e}", tmp_dir.display()))?;

    set_progress(
        progress,
        Some("Installing SpongeBob SquarePants Typing…"),
        &format!("Copying 0.0 MB / {}…", format_mb(total_bytes)),
        Some(pct_start),
    );

    let mut copied = 0u64;
    let mut last_update = Instant::now() - Duration::from_secs(1);

    copy_dir_with_progress(
        &hd_src,
        &tmp_dir.join("HD"),
        &mut copied,
        total_bytes,
        pct_start,
        pct_end,
        progress,
        &mut last_update,
    )
    .map_err(|e| format!("Failed copying HD/ game files: {e}"))?;

    copy_dir_with_progress(
        &data_src,
        &tmp_dir.join("data"),
        &mut copied,
        total_bytes,
        pct_start,
        pct_end,
        progress,
        &mut last_update,
    )
    .map_err(|e| format!("Failed copying data/ game assets: {e}"))?;

    if let Some(ref pdf) = guide_pdf {
        let dst_pdf = tmp_dir.join("User's Guide.pdf");
        let _ = copy_file_chunked(
            pdf,
            &dst_pdf,
            &mut copied,
            total_bytes,
            pct_start,
            pct_end,
            progress,
            &mut last_update,
        );
    }

    if let Some(rsrc) = rsrc_bytes {
        set_progress(
            progress,
            None,
            "Preserving Classic Mac resource fork (SPT.rsrc)…",
            Some(pct_end),
        );
        let dst_rsrc = tmp_dir
            .join("HD")
            .join("SpongeBob SquarePants Typing")
            .join("mac")
            .join("SPT.rsrc");
        let _ = fs::write(&dst_rsrc, rsrc);
    }

    // Swap atomically into `dest_dir`
    let _ = fs::remove_dir_all(dest_dir);
    fs::rename(&tmp_dir, dest_dir)
        .map_err(|e| format!("Failed finalizing imported game data: {e}"))?;

    set_progress(progress, Some("Import Complete"), "Ready to launch!", Some(100.0));
    validate_game_root(dest_dir)
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn run_cmde_extract_privileged(
    cmde_cli: &Path,
    source: &str,
    staging_dir: &Path,
) -> Result<(), String> {
    let uid = unsafe { libc_getuid() };
    let cmd = format!(
        "{} extract {} -o {} --format native --no-root-folder && chown -R {} {}",
        shell_quote(&cmde_cli.to_string_lossy()),
        shell_quote(source),
        shell_quote(&staging_dir.to_string_lossy()),
        uid,
        shell_quote(&staging_dir.to_string_lossy()),
    );
    let escaped = cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("do shell script \"{escaped}\" with administrator privileges");
    let out = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .map_err(|e| format!("Could not launch macOS authorization dialog: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            "Administrator authorization was cancelled or failed.".to_string()
        } else {
            stderr
        })
    }
}

unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

enum CmdeExtractOutcome {
    Done(Result<PathBuf, String>),
    NeedsAdmin { staging: PathBuf },
}

/// Run `cmde-cli extract` on a background thread while polling extracted byte count to drive
/// the progress bar smoothly from 0% to 65%, then copy `HD/` + `data/` + `User's Guide.pdf`
/// from 65% to 100%.
fn import_via_cmde_with_progress(
    mtm: MainThreadMarker,
    cmde_cli: &Path,
    source: &str,
    bsd_to_unmount: Option<&str>,
    user_data_root: &Path,
) -> Result<PathBuf, String> {
    let cli = cmde_cli.to_path_buf();
    let src_str = source.to_string();
    let bsd_owned = bsd_to_unmount.map(str::to_string);
    let udata = user_data_root.to_path_buf();

    // Estimate expected extracted size (~444–530 MB for SpongeBob Typing CD)
    let expected_extract_bytes: u64 = fs::metadata(source)
        .ok()
        .filter(|m| m.is_file() && m.len() > 10 * 1024 * 1024)
        .map(|m| (m.len() as f64 * 0.92) as u64)
        .unwrap_or(520 * 1024 * 1024);

    let outcome = run_with_progress(
        mtm,
        "Importing SpongeBob SquarePants Typing",
        "Reading Classic Mac HFS Disc…",
        "Preparing Classic Mac Disc Extractor (CMDE)…",
        move |progress| {
            if let Some(ref bsd) = bsd_owned {
                set_progress(
                    &progress,
                    Some("Preparing Optical Disc…"),
                    &format!("Unmounting ISO 9660 layer on /dev/{bsd}…"),
                    Some(2.0),
                );
                let _ = Command::new("/usr/sbin/diskutil")
                    .args(["unmountDisk", &format!("/dev/{bsd}")])
                    .output();
            }

            let staging = udata.join(".cmde-extract-staging");
            let _ = fs::remove_dir_all(&staging);
            if let Err(e) = fs::create_dir_all(&staging) {
                return CmdeExtractOutcome::Done(Err(format!(
                    "Could not create staging directory: {e}"
                )));
            }

            set_progress(
                &progress,
                Some("Extracting Classic Mac HFS Disc (CMDE)…"),
                "Scanning HFS B-tree catalog…",
                Some(4.0),
            );

            let mut child = match Command::new(&cli)
                .args([
                    "extract",
                    &src_str,
                    "-o",
                    &staging.to_string_lossy(),
                    "--format",
                    "native",
                    "--no-root-folder",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    let _ = fs::remove_dir_all(&staging);
                    return CmdeExtractOutcome::Done(Err(format!(
                        "Failed to launch bundled cmde-cli: {e}"
                    )));
                }
            };

            // Poll extracted bytes while cmde-cli runs so the progress bar moves smoothly (4% -> 65%)
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {
                        let bytes = dir_size_bytes(&staging);
                        let frac = (bytes as f64 / expected_extract_bytes as f64).clamp(0.0, 0.98);
                        let pct = 4.0 + frac * 61.0;
                        set_progress(
                            &progress,
                            None,
                            &format!("Extracting Classic Mac HFS files… ({} extracted)", format_mb(bytes)),
                            Some(pct),
                        );
                        thread::sleep(Duration::from_millis(150));
                    }
                    Err(_) => break,
                }
            }

            let out = match child.wait_with_output() {
                Ok(o) => o,
                Err(e) => {
                    let _ = fs::remove_dir_all(&staging);
                    return CmdeExtractOutcome::Done(Err(format!("cmde-cli wait failed: {e}")));
                }
            };

            if !out.status.success() {
                let err_text = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let is_raw_device = bsd_owned.is_some() || src_str.starts_with("/dev/");
                if is_raw_device
                    && (err_text.to_lowercase().contains("permission")
                        || err_text.to_lowercase().contains("denied")
                        || err_text.to_lowercase().contains("errno 13"))
                {
                    return CmdeExtractOutcome::NeedsAdmin { staging };
                }
                let _ = fs::remove_dir_all(&staging);
                return CmdeExtractOutcome::Done(Err(if err_text.is_empty() {
                    "cmde-cli could not read a Classic Mac HFS volume from that source.".to_string()
                } else {
                    err_text
                }));
            }

            let dest = imported_game_dir(&udata);
            let res = import_from_folder_inner(&staging, &dest, 65.0, 100.0, &progress);
            let _ = fs::remove_dir_all(&staging);
            CmdeExtractOutcome::Done(res)
        },
    );

    match outcome {
        CmdeExtractOutcome::Done(res) => res,
        CmdeExtractOutcome::NeedsAdmin { staging } => {
            if !show_admin_prompt_alert(source) {
                let _ = fs::remove_dir_all(&staging);
                return Err("Import cancelled.".to_string());
            }
            let cli2 = cmde_cli.to_path_buf();
            let src2 = source.to_string();
            let udata2 = user_data_root.to_path_buf();
            run_with_progress(
                mtm,
                "Importing SpongeBob SquarePants Typing",
                "Extracting Classic Mac CD (Authorized)…",
                "Waiting for macOS administrator permission…",
                move |progress| {
                    set_progress(
                        &progress,
                        Some("Extracting Classic Mac CD (Authorized)…"),
                        "Reading raw HFS sectors via CMDE (this may take 1–2 minutes for a physical CD)…",
                        None,
                    );
                    if let Err(e) = run_cmde_extract_privileged(&cli2, &src2, &staging) {
                        let _ = fs::remove_dir_all(&staging);
                        return Err(e);
                    }
                    let dest = imported_game_dir(&udata2);
                    let res = import_from_folder_inner(&staging, &dest, 65.0, 100.0, &progress);
                    let _ = fs::remove_dir_all(&staging);
                    res
                },
            )
        }
    }
}

fn import_from_folder_with_progress(
    mtm: MainThreadMarker,
    src_dir: &Path,
    dest_dir: &Path,
) -> Result<PathBuf, String> {
    let src = src_dir.to_path_buf();
    let dst = dest_dir.to_path_buf();
    run_with_progress(
        mtm,
        "Importing SpongeBob SquarePants Typing",
        "Importing Game Files…",
        "Scanning folder contents…",
        move |progress| import_from_folder_inner(&src, &dst, 0.0, 100.0, &progress),
    )
}

fn ensure_app_active(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}

fn show_error_alert(mtm: MainThreadMarker, title: &str, body: &str) {
    unsafe {
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(body));
        alert.addButtonWithTitle(&NSString::from_str("OK"));
        alert.runModal();
    }
}

fn show_info_alert(mtm: MainThreadMarker, title: &str, body: &str) {
    unsafe {
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Informational);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(body));
        alert.addButtonWithTitle(&NSString::from_str("OK"));
        alert.runModal();
    }
}

fn show_admin_prompt_alert(device: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    unsafe {
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Informational);
        alert.setMessageText(&NSString::from_str(
            "Administrator Permission Needed for CD Drive",
        ));
        alert.setInformativeText(&NSString::from_str(&format!(
            "macOS restricts raw reads on Classic HFS optical discs ({device}).\n\nClick Authorize to extract the SpongeBob SquarePants Typing files using the built-in Classic Mac Disc Extractor, or Cancel to choose a .iso/.cdr image instead."
        )));
        alert.addButtonWithTitle(&NSString::from_str("Authorize"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.runModal() == NSAlertFirstButtonReturn
    }
}

fn pick_disc_image_or_folder(mtm: MainThreadMarker) -> Option<PathBuf> {
    unsafe {
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(true);
        panel.setAllowsMultipleSelection(false);
        panel.setTitle(Some(&NSString::from_str(
            "Select SpongeBob Typing Disc Image (.iso/.cdr/.toast/.dsk) or Folder",
        )));
        panel.setPrompt(Some(&NSString::from_str("Import")));
        let resp = panel.runModal();
        if resp != NSModalResponseOK {
            return None;
        }
        let url = panel.URL()?;
        let path_str = url.path()?;
        Some(PathBuf::from(path_str.to_string()))
    }
}

/// Present a native macOS `NSSavePanel` letting the user choose where to save a copy
/// of the original `User's Guide.pdf` from their imported game files.
pub fn prompt_save_user_guide_pdf(game_root: &Path) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(src_pdf) = find_user_guide_pdf(game_root) else {
        show_info_alert(
            mtm,
            "User's Guide PDF Not Found",
            "No User's Guide PDF was found in your imported game files.\n\nIf you imported from a folder that omitted `User's Guide.pdf`, use SpongeBob SquarePants Typing → Import Game Disc / ISO… (⌘O) to re-import from your full disc or ISO.",
        );
        return;
    };

    let dest_path: Option<PathBuf> = unsafe {
        let panel = NSSavePanel::savePanel(mtm);
        panel.setTitle(Some(&NSString::from_str("Save User's Guide PDF")));
        panel.setPrompt(Some(&NSString::from_str("Save PDF")));
        panel.setNameFieldStringValue(&NSString::from_str(
            "SpongeBob SquarePants Typing - User's Guide.pdf",
        ));
        if panel.runModal() != NSModalResponseOK {
            None
        } else {
            panel
                .URL()
                .and_then(|u| u.path())
                .map(|p| PathBuf::from(p.to_string()))
        }
    };

    let Some(dst) = dest_path else {
        return;
    };

    match fs::copy(&src_pdf, &dst) {
        Ok(_) => unsafe {
            let alert = NSAlert::new(mtm);
            alert.setAlertStyle(NSAlertStyle::Informational);
            alert.setMessageText(&NSString::from_str("User's Guide Saved"));
            alert.setInformativeText(&NSString::from_str(&format!(
                "Saved User's Guide PDF to:\n{}",
                dst.display()
            )));
            alert.addButtonWithTitle(&NSString::from_str("OK"));
            alert.addButtonWithTitle(&NSString::from_str("Reveal in Finder"));
            if alert.runModal() == NSAlertSecondButtonReturn {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&dst.to_string_lossy()));
                let urls = NSArray::from_id_slice(&[url]);
                NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
            }
        },
        Err(e) => show_error_alert(
            mtm,
            "Could Not Save User's Guide PDF",
            &format!("Failed writing {}: {e}", dst.display()),
        ),
    }
}

/// Post-import dialog letting the user optionally save `User's Guide.pdf` before launching.
fn offer_post_import_user_guide(mtm: MainThreadMarker, imported_root: &Path) {
    let Some(pdf_path) = find_user_guide_pdf(imported_root) else {
        return;
    };
    let size_label = fs::metadata(&pdf_path)
        .map(|m| format_mb(m.len()))
        .unwrap_or_else(|_| "PDF".to_string());

    let choice = unsafe {
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Informational);
        alert.setMessageText(&NSString::from_str("Import Complete!"));
        alert.setInformativeText(&NSString::from_str(&format!(
            "SpongeBob SquarePants Typing has been imported into Application Support and is ready to play.\n\nWould you also like to save a copy of the original User's Guide ({size_label}) to your computer? (You can also export it anytime later from Help → Save User's Guide PDF…)"
        )));
        alert.addButtonWithTitle(&NSString::from_str("Launch Game"));
        alert.addButtonWithTitle(&NSString::from_str("Save User's Guide PDF…"));
        alert.runModal()
    };

    if choice == NSAlertSecondButtonReturn {
        prompt_save_user_guide_pdf(imported_root);
    }
}

/// Run the native macOS First-Run Setup flow to import game assets into `user_data_root/game-data`.
/// Returns `Some(imported_root)` on success, or `None` if the user chose Quit.
pub fn run_first_run_importer(user_data_root: &Path) -> Option<PathBuf> {
    let mtm = MainThreadMarker::new()?;
    ensure_app_active(mtm);

    let cmde_cli = find_cmde_cli();

    loop {
        let mounted_vol = detect_mounted_game_volume();
        let optical_discs = cmde_cli
            .as_deref()
            .map(detect_optical_discs)
            .unwrap_or_default();

        let (choice, primary_disc, primary_vol) = unsafe {
            let alert = NSAlert::new(mtm);
            alert.setAlertStyle(NSAlertStyle::Informational);
            alert.setMessageText(&NSString::from_str("Import SpongeBob SquarePants Typing"));

            if let Some(ref vol) = mounted_vol {
                alert.setInformativeText(&NSString::from_str(&format!(
                    "Detected mounted disc at:\n{}\n\nThis open-source recompiler includes no copyrighted game files. Click Import to copy the game assets once into Application Support.",
                    vol.display()
                )));
                alert.addButtonWithTitle(&NSString::from_str("Import from Mounted Disc"));
                alert.addButtonWithTitle(&NSString::from_str("Choose .iso / Folder…"));
                alert.addButtonWithTitle(&NSString::from_str("Quit"));
                let resp = alert.runModal();
                (resp, None, Some(vol.clone()))
            } else if let Some(disc) = optical_discs.first() {
                alert.setInformativeText(&NSString::from_str(&format!(
                    "Detected optical disc:\n{}\n\nmacOS can no longer natively mount Classic HFS CDs, so this app uses its built-in Classic Mac Disc Extractor (CMDE) to read the disc directly and save the game files into Application Support.",
                    disc.display_label()
                )));
                alert.addButtonWithTitle(&NSString::from_str("Import from Inserted CD"));
                alert.addButtonWithTitle(&NSString::from_str("Choose .iso / Folder…"));
                alert.addButtonWithTitle(&NSString::from_str("Scan Again"));
                alert.addButtonWithTitle(&NSString::from_str("Quit"));
                let resp = alert.runModal();
                (resp, Some(disc.clone()), None)
            } else {
                let cmde_note = if cmde_cli.is_some() {
                    "Insert your original SpongeBob SquarePants Typing CD (then click Scan for CD), or select a disc image (.iso, .cdr, .toast, .dsk, .bin) or extracted SpongeBob Typing folder."
                } else {
                    "Select an extracted SpongeBob Typing folder containing HD/ and data/."
                };
                alert.setInformativeText(&NSString::from_str(&format!(
                    "This open-source app contains no copyrighted game files.\n\n{cmde_note}\n\nYour game files are imported once into Application Support and recompiled natively on your Mac."
                )));
                alert.addButtonWithTitle(&NSString::from_str("Choose Disc Image or Folder…"));
                alert.addButtonWithTitle(&NSString::from_str("Scan for CD"));
                alert.addButtonWithTitle(&NSString::from_str("Quit"));
                let resp = alert.runModal();
                (resp, None, None)
            }
        };

        // Branch 1: Already-mounted HFS+ volume
        if let Some(vol) = primary_vol {
            if choice == NSAlertFirstButtonReturn {
                match import_from_folder_with_progress(
                    mtm,
                    &vol,
                    &imported_game_dir(user_data_root),
                ) {
                    Ok(root) => {
                        offer_post_import_user_guide(mtm, &root);
                        return Some(root);
                    }
                    Err(e) => show_error_alert(mtm, "Import Failed", &e),
                }
                continue;
            } else if choice == NSAlertSecondButtonReturn {
                if let Some(res) = handle_manual_pick(mtm, cmde_cli.as_deref(), user_data_root) {
                    offer_post_import_user_guide(mtm, &res);
                    return Some(res);
                }
                continue;
            } else {
                return None;
            }
        }

        // Branch 2: Physical optical disc detected via cmde-cli
        if let Some(disc) = primary_disc {
            if choice == NSAlertFirstButtonReturn {
                if let Some(ref cli) = cmde_cli {
                    let bsd_unmount = if disc.mounted {
                        Some(disc.bsd_name.as_str())
                    } else {
                        None
                    };
                    match import_via_cmde_with_progress(
                        mtm,
                        cli,
                        &disc.raw_device,
                        bsd_unmount,
                        user_data_root,
                    ) {
                        Ok(root) => {
                            offer_post_import_user_guide(mtm, &root);
                            return Some(root);
                        }
                        Err(e) => show_error_alert(mtm, "CD Import Failed", &e),
                    }
                }
                continue;
            } else if choice == NSAlertSecondButtonReturn {
                if let Some(res) = handle_manual_pick(mtm, cmde_cli.as_deref(), user_data_root) {
                    offer_post_import_user_guide(mtm, &res);
                    return Some(res);
                }
                continue;
            } else if choice == NSAlertThirdButtonReturn {
                continue; // Scan Again
            } else {
                return None; // Quit (4th button)
            }
        }

        // Branch 3: No CD detected yet
        if choice == NSAlertFirstButtonReturn {
            if let Some(res) = handle_manual_pick(mtm, cmde_cli.as_deref(), user_data_root) {
                offer_post_import_user_guide(mtm, &res);
                return Some(res);
            }
            continue;
        } else if choice == NSAlertSecondButtonReturn {
            continue; // Scan for CD
        } else {
            return None; // Quit
        }
    }
}

fn handle_manual_pick(
    mtm: MainThreadMarker,
    cmde_cli: Option<&Path>,
    user_data_root: &Path,
) -> Option<PathBuf> {
    let picked = pick_disc_image_or_folder(mtm)?;
    let res = if picked.is_dir() {
        import_from_folder_with_progress(mtm, &picked, &imported_game_dir(user_data_root))
    } else if let Some(cli) = cmde_cli {
        import_via_cmde_with_progress(mtm, cli, &picked.to_string_lossy(), None, user_data_root)
    } else {
        Err(
            "Selected a disc image file, but the bundled `cmde-cli` helper was not found inside the app bundle. Please select an extracted `SpongeBob Typing` folder instead."
                .to_string(),
        )
    };

    match res {
        Ok(root) => Some(root),
        Err(e) => {
            show_error_alert(mtm, "Could Not Import Game Files", &e);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_appledouble_resource_fork() {
        // Minimal valid AppleDouble header with entry ID 2 (Resource Fork)
        let mut ad = Vec::new();
        ad.extend_from_slice(&0x0005_1607u32.to_be_bytes()); // magic
        ad.extend_from_slice(&0x0002_0000u32.to_be_bytes()); // version
        ad.extend_from_slice(&[0u8; 16]); // filler
        ad.extend_from_slice(&1u16.to_be_bytes()); // 1 entry
        // Entry 0: id=2, offset=38, length=4
        ad.extend_from_slice(&2u32.to_be_bytes());
        ad.extend_from_slice(&38u32.to_be_bytes());
        ad.extend_from_slice(&4u32.to_be_bytes());
        ad.extend_from_slice(b"TEST");
        assert_eq!(extract_appledouble_rsrc(&ad).as_deref(), Some(&b"TEST"[..]));
    }

    #[test]
    fn parses_cmde_drives_output_line() {
        let sample = "disk4 (/dev/rdisk4) - Apple USB SuperDrive [CD-ROM] mounted=true kind=cd9660 name=SPONGEBOB";
        let (left, rest) = sample.split_once(" (").unwrap();
        let (raw_dev, after_paren) = rest.split_once(") - ").unwrap();
        let (model, after_bracket) = after_paren.split_once(" [").unwrap();
        let (media, kv) = after_bracket.split_once("] ").unwrap();
        assert_eq!(left, "disk4");
        assert_eq!(raw_dev, "/dev/rdisk4");
        assert_eq!(model, "Apple USB SuperDrive");
        assert_eq!(media, "CD-ROM");
        assert!(kv.contains("mounted=true"));
        assert_eq!(kv.split_once("name=").unwrap().1, "SPONGEBOB");
    }

    #[test]
    fn finds_real_user_guide_pdf() {
        let disc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../SpongeBob Typing");
        if disc.is_dir() {
            let pdf = find_user_guide_pdf(&disc).expect("User's Guide.pdf should be detected");
            assert!(pdf.file_name().unwrap().to_string_lossy().contains("Guide"));
        }
    }
}

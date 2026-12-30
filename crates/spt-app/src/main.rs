mod audio_out;
mod importer;
mod keymap;
mod macos_menu;
mod metal_renderer;
mod print_out;

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::thread;

use carbon_shim::{CarbonShim, HostBridge, HostEvent, PrintJob, SCREEN_HEIGHT, SCREEN_WIDTH};
use macos_menu::MenuAction;
use metal_renderer::{MetalRenderer, UpscaleMode};
use pef::{LoadedPefImage, PefFile, ResourceFork};
use ppc_jit::PpcJitCompiler;
use ppc_runtime::{Runtime, RuntimeError};
use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{Fullscreen, Window, WindowId};

#[derive(Debug)]
enum UserEvent {
    FrameReady,
    PrintJob(PrintJob),
    Menu(MenuAction),
    GuestExited,
}

fn find_game_disc_root(
    explicit: Option<PathBuf>,
    user_data_root: &Path,
    require_import: bool,
) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if let Ok(valid) = importer::validate_game_root(&p) {
            return Some(valid);
        }
    }
    if let Ok(env_p) = env::var("SPT_GAME_DIR") {
        let p = PathBuf::from(env_p);
        if let Ok(valid) = importer::validate_game_root(&p) {
            return Some(valid);
        }
    }
    // Check inside .app/Contents/Resources/SpongeBob Typing (personal self-contained bundle)
    if !require_import {
        if let Ok(exe) = env::current_exe() {
            if let Some(macos_dir) = exe.parent() {
                if let Some(contents_dir) = macos_dir.parent() {
                    let bundled = contents_dir.join("Resources").join("SpongeBob Typing");
                    if let Ok(valid) = importer::validate_game_root(&bundled) {
                        return Some(valid);
                    }
                }
            }
        }
    }
    // Check imported game data in ~/Library/Application Support/SpongeBob SquarePants Typing/game-data
    let imported = importer::imported_game_dir(user_data_root);
    if let Ok(valid) = importer::validate_game_root(&imported) {
        return Some(valid);
    }
    if require_import {
        return None;
    }
    // Check adjacent to the .app bundle and upward from target/release or target/debug
    if let Ok(exe) = env::current_exe() {
        if let Some(macos_dir) = exe.parent() {
            if let Some(contents_dir) = macos_dir.parent() {
                if let Some(app_bundle) = contents_dir.parent() {
                    if let Some(parent_of_app) = app_bundle.parent() {
                        let beside = parent_of_app.join("SpongeBob Typing");
                        if let Ok(valid) = importer::validate_game_root(&beside) {
                            return Some(valid);
                        }
                    }
                }
            }
            for anc in macos_dir.ancestors().take(5) {
                let candidate = anc.join("SpongeBob Typing");
                if let Ok(valid) = importer::validate_game_root(&candidate) {
                    return Some(valid);
                }
            }
        }
    }
    let cwd = PathBuf::from("SpongeBob Typing");
    if let Ok(valid) = importer::validate_game_root(&cwd) {
        return Some(valid);
    }
    None
}

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

fn init_log_file(user_data_root: &Path) {
    let p = user_data_root.join("spt.log");
    let _ = fs::write(&p, "");
    let _ = LOG_PATH.set(p);
}

fn log_line(msg: &str) {
    eprintln!("{msg}");
    if let Some(p) = LOG_PATH.get() {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

fn resolve_user_data_dir() -> PathBuf {
    if let Ok(home) = env::var("HOME") {
        let app_sup = PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("SpongeBob SquarePants Typing");
        if fs::create_dir_all(&app_sup).is_ok() {
            return app_sup;
        }
    }
    let tmp = env::temp_dir().join("spongebob-typing-userdata");
    let _ = fs::create_dir_all(&tmp);
    tmp
}

fn load_spt_rsrc(spt_path: &Path) -> ResourceFork {
    importer::read_spt_resource_fork_bytes(spt_path)
        .and_then(|b| ResourceFork::parse(&b).ok())
        .unwrap_or_default()
}

fn load_saved_filter(user_data_root: &Path) -> UpscaleMode {
    let pref = user_data_root.join("display.pref");
    fs::read_to_string(pref)
        .ok()
        .and_then(|s| UpscaleMode::from_pref_str(&s))
        .unwrap_or(UpscaleMode::CartoonHd)
}

fn save_filter_pref(user_data_root: &Path, mode: UpscaleMode) {
    let pref = user_data_root.join("display.pref");
    let _ = fs::write(pref, mode.as_pref_str());
}

struct GuestLaunchConfig {
    img: Arc<LoadedPefImage>,
    rsrc: ResourceFork,
    disc_root: PathBuf,
    user_data_root: PathBuf,
    main_addr: u32,
    skip_movies: bool,
    verbose: bool,
}

struct SptApp {
    host: Arc<HostBridge>,
    proxy: EventLoopProxy<UserEvent>,
    disc_root: PathBuf,
    user_data_root: PathBuf,
    initial_filter: UpscaleMode,
    pending_guest: Option<GuestLaunchConfig>,
    window: Option<Arc<Window>>,
    metal: Option<MetalRenderer>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    /// Private copy of latest 800x600 frame so `host.framebuffer` mutex is never held across Metal VSync.
    local_fb: Vec<u32>,
    modifiers: ModifiersState,
    cursor_inside: bool,
    last_frame_seq: u64,
    redraw_queued: bool,
    guest_exited: bool,
}

impl SptApp {
    fn queue_redraw(&mut self) {
        if !self.redraw_queued {
            if let Some(win) = &self.window {
                self.redraw_queued = true;
                win.request_redraw();
            }
        }
    }

    fn redraw(&mut self) {
        self.redraw_queued = false;
        let Some(win) = &self.window else {
            self.host.mark_frame_consumed();
            return;
        };
        let phys = win.inner_size();
        if phys.width == 0 || phys.height == 0 {
            self.host.mark_frame_consumed();
            return;
        }
        let seq = self.host.frame_seq.load(Ordering::Acquire);
        {
            let Ok(src) = self.host.framebuffer.lock() else {
                self.host.mark_frame_consumed();
                return;
            };
            if self.local_fb.len() == src.len() {
                self.local_fb.copy_from_slice(&src);
            } else {
                self.local_fb = src.clone();
            }
        }

        if let Some(metal) = &mut self.metal {
            let ok = metal.draw(&self.local_fb, phys.width, phys.height);
            // Clear frame_pending AFTER Metal finishes so the guest thread can never
            // re-signal CFRunLoopSource0 while nextDrawable() is waiting for VSync.
            self.host.mark_frame_consumed();
            if ok {
                self.last_frame_seq = seq;
                if self.host.frame_seq.load(Ordering::Acquire) != seq {
                    self.queue_redraw();
                }
            } else {
                self.queue_redraw();
            }
            return;
        }

        let Some(surface) = &mut self.surface else {
            self.host.mark_frame_consumed();
            return;
        };
        let (Some(pw), Some(ph)) = (NonZeroU32::new(phys.width), NonZeroU32::new(phys.height))
        else {
            self.host.mark_frame_consumed();
            return;
        };
        if surface.resize(pw, ph).is_err() {
            self.host.mark_frame_consumed();
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            self.host.mark_frame_consumed();
            return;
        };

        let dw = pw.get() as usize;
        let dh = ph.get() as usize;
        let sw = SCREEN_WIDTH as usize;
        let sh = SCREEN_HEIGHT as usize;

        if dw == sw && dh == sh {
            buffer.copy_from_slice(&self.local_fb[..dw * dh]);
        } else {
            for dy in 0..dh {
                let sy = (dy * sh) / dh;
                let srow = &self.local_fb[sy * sw..(sy + 1) * sw];
                let drow = &mut buffer[dy * dw..(dy + 1) * dw];
                for dx in 0..dw {
                    let sx = (dx * sw) / dw;
                    drow[dx] = srow[sx];
                }
            }
        }
        let _ = buffer.present();
        self.host.mark_frame_consumed();
        self.last_frame_seq = seq;
    }

    fn apply_filter_mode(&mut self, mode: UpscaleMode) {
        if let Some(metal) = &mut self.metal {
            metal.mode = mode;
            let label = mode.label();
            eprintln!("[Metal] Upscale mode -> {label}");
            save_filter_pref(&self.user_data_root, mode);
            macos_menu::update_filter_checkmarks(mode);
            if let Some(win) = &self.window {
                win.set_title(&format!(
                    "SpongeBob SquarePants Typing — {label} (⌘U Filter · ⌘F Fullscreen)"
                ));
                win.request_redraw();
            }
        }
    }

    fn toggle_fullscreen(&self) {
        if let Some(win) = &self.window {
            if win.fullscreen().is_some() {
                win.set_fullscreen(None);
            } else {
                win.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
    }

    fn sync_modifiers(&self) -> u16 {
        let caps = keymap::caps_lock_active();
        let mac_mods = keymap::modifiers_to_mac(self.modifiers, caps);
        self.host.modifiers.store(mac_mods as u32, Ordering::Relaxed);
        mac_mods
    }

    fn physical_to_game_coords(&self, px: f64, py: f64) -> (i32, i32) {
        let Some(win) = &self.window else {
            return (px as i32, py as i32);
        };
        let phys = win.inner_size();
        if phys.width == 0 || phys.height == 0 {
            return (0, 0);
        }
        let (vx, vy, vw, vh) = if self.metal.is_some() {
            MetalRenderer::aspect_viewport(phys.width as f64, phys.height as f64)
        } else {
            (0.0, 0.0, phys.width as f64, phys.height as f64)
        };
        let gx = (((px - vx) * (SCREEN_WIDTH as f64)) / vw.max(1.0)) as i32;
        let gy = (((py - vy) * (SCREEN_HEIGHT as f64)) / vh.max(1.0)) as i32;
        (
            gx.clamp(0, (SCREEN_WIDTH as i32) - 1),
            gy.clamp(0, (SCREEN_HEIGHT as i32) - 1),
        )
    }
}

impl ApplicationHandler<UserEvent> for SptApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Start at 1024x768 (crisp 4:3 showcase for Metal upscaling) with 800x600 min size
        let initial_label = self.initial_filter.label();
        let attrs = Window::default_attributes()
            .with_title(format!(
                "SpongeBob SquarePants Typing — {initial_label} (⌘U Filter · ⌘F Fullscreen)"
            ))
            .with_inner_size(LogicalSize::new(1024.0, 768.0))
            .with_min_inner_size(LogicalSize::new(SCREEN_WIDTH as f64, SCREEN_HEIGHT as f64));

        let win = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create macOS window"),
        );
        // Hide the macOS system cursor so SPT's custom SpongeBob hand cursor isn't doubled.
        win.set_cursor_visible(false);

        if let Some(mut metal) = MetalRenderer::new(&win) {
            metal.mode = self.initial_filter;
            log_line(&format!(
                "[Display] Metal initialized (mode={}, phys={}x{})",
                self.initial_filter.label(),
                win.inner_size().width,
                win.inner_size().height
            ));
            self.metal = Some(metal);
        } else {
            log_line("[Display] Metal unavailable; falling back to softbuffer");
            let ctx = Context::new(win.clone()).expect("softbuffer context failed");
            let surface = Surface::new(&ctx, win.clone()).expect("softbuffer surface failed");
            self.surface = Some(surface);
        }

        // Install the native macOS menu bar (SpongeBob SquarePants Typing / View / Window)
        let menu_proxy = self.proxy.clone();
        macos_menu::install_menu_bar(self.initial_filter, move |act| {
            let _ = menu_proxy.send_event(UserEvent::Menu(act));
        });

        win.focus_window();
        self.window = Some(win);
        self.sync_modifiers();
        self.redraw();

        // Spawn the PowerPC guest thread ONLY after the macOS window, Metal layer, and menu bar
        // are completely initialized so Finder launches never race with AppKit startup.
        if let Some(cfg) = self.pending_guest.take() {
            let guest_host = self.host.clone();
            let proxy_for_guest = self.proxy.clone();
            log_line(&format!(
                "[SPT] Spawning guest thread (main=0x{:08x}, disc={}, userdata={})",
                cfg.main_addr,
                cfg.disc_root.display(),
                cfg.user_data_root.display()
            ));
            if let Err(e) = thread::Builder::new()
                .name("spt-guest".into())
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    let mut shim = CarbonShim::with_host(
                        cfg.rsrc,
                        cfg.disc_root,
                        cfg.user_data_root,
                        guest_host,
                    );
                    shim.interactive = true;
                    shim.skip_bink_movies = cfg.skip_movies;
                    shim.log_all_calls = cfg.verbose;
                    shim.stub_unimplemented = true;

                    let mut rt = Runtime::new(&cfg.img, Box::new(shim));
                    match PpcJitCompiler::new(cfg.img.clone()) {
                        Ok(jit) => {
                            rt.set_jit_compiler(Box::new(jit));
                            log_line("[SPT] Backend: Cranelift native JIT");
                        }
                        Err(e) => {
                            log_line(&format!("[SPT] Failed to initialize Cranelift JIT: {e}"));
                            let _ = proxy_for_guest.send_event(UserEvent::GuestExited);
                            return;
                        }
                    }
                    carbon_shim::register_fast_hooks(&mut rt);

                    match rt.call_guest(cfg.main_addr) {
                        Ok(()) | Err(RuntimeError::ExitToShell) => {
                            log_line("[SPT] Guest exited cleanly.");
                        }
                        Err(e) => {
                            log_line(&format!(
                                "[SPT] Guest stopped: {e}\n{}",
                                rt.format_backtrace()
                            ));
                        }
                    }
                    let _ = proxy_for_guest.send_event(UserEvent::GuestExited);
                })
            {
                log_line(&format!("[SPT] Failed to spawn guest thread: {e}"));
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::FrameReady => {
                // Schedule redraw through AppKit's normal display cycle instead of blocking
                // inside CFRunLoopSource0 so macOS mouse/keyboard NSEvents are never starved.
                self.queue_redraw();
            }
            UserEvent::PrintJob(job) => {
                // Show macOS cursor while the native Print dialog is open so the user can interact with it.
                self.cursor_inside = false;
                if let Some(win) = &self.window {
                    win.set_cursor_visible(true);
                }
                print_out::run_macos_print_dialog(job);
                self.redraw();
            }
            UserEvent::Menu(action) => match action {
                MenuAction::SetFilter(mode) => self.apply_filter_mode(mode),
                MenuAction::CycleFilter => {
                    if let Some(metal) = &self.metal {
                        let next = metal.mode.next();
                        self.apply_filter_mode(next);
                    }
                }
                MenuAction::ToggleFullscreen => self.toggle_fullscreen(),
                MenuAction::ImportGameData => {
                    self.cursor_inside = false;
                    if let Some(win) = &self.window {
                        win.set_cursor_visible(true);
                    }
                    if let Some(imported) = importer::run_first_run_importer(&self.user_data_root) {
                        log_line(&format!(
                            "[SPT] Re-imported game assets into {} (relaunch to load new files).",
                            imported.display()
                        ));
                    }
                }
                MenuAction::SaveUserGuide => {
                    self.cursor_inside = false;
                    if let Some(win) = &self.window {
                        win.set_cursor_visible(true);
                    }
                    importer::prompt_save_user_guide_pdf(&self.disc_root);
                }
                MenuAction::QuitApp => {
                    self.host.quit_requested.store(true, Ordering::Relaxed);
                    event_loop.exit();
                }
            },
            UserEvent::GuestExited => {
                self.guest_exited = true;
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.host.quit_requested.store(true, Ordering::Relaxed);
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor_inside = true;
                if let Some(win) = &self.window {
                    win.set_cursor_visible(false);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_inside = false;
                if let Some(win) = &self.window {
                    win.set_cursor_visible(true);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if !self.cursor_inside {
                    self.cursor_inside = true;
                    if let Some(win) = &self.window {
                        win.set_cursor_visible(false);
                    }
                }
                let (gx, gy) = self.physical_to_game_coords(position.x, position.y);
                self.host.set_mouse_pos(gx, gy);
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let (mx, my) = self.host.mouse_pos();
                let mods = self.sync_modifiers();
                match state {
                    ElementState::Pressed => {
                        self.host.mouse_down.store(true, Ordering::Relaxed);
                        self.host.push_event(HostEvent::MouseDown {
                            x: mx,
                            y: my,
                            modifiers: mods,
                        });
                    }
                    ElementState::Released => {
                        self.host.mouse_down.store(false, Ordering::Relaxed);
                        self.host.push_event(HostEvent::MouseUp {
                            x: mx,
                            y: my,
                            modifiers: mods,
                        });
                    }
                }
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
                self.sync_modifiers();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.sync_modifiers();
                // App-level macOS shortcuts fallback (also bound in the native macOS menu bar)
                if event.state == ElementState::Pressed && self.modifiers.super_key() {
                    match event.text.as_deref() {
                        Some("q") | Some("Q") => {
                            self.host.quit_requested.store(true, Ordering::Relaxed);
                            event_loop.exit();
                            return;
                        }
                        Some("u") | Some("U") => {
                            if let Some(metal) = &self.metal {
                                let next = metal.mode.next();
                                self.apply_filter_mode(next);
                            }
                            return;
                        }
                        Some("f") | Some("F") => {
                            self.toggle_fullscreen();
                            return;
                        }
                        _ => {}
                    }
                }
                let mac_keycode = keymap::physical_to_mac_keycode(event.physical_key);
                if let Some(mac_char) =
                    keymap::event_to_mac_char(event.physical_key, event.text.as_deref())
                {
                    let mods = self.host.mac_modifiers();
                    match event.state {
                        ElementState::Pressed => {
                            self.host.push_event(HostEvent::KeyDown {
                                mac_char,
                                mac_keycode,
                                modifiers: mods,
                                auto_key: event.repeat,
                            });
                        }
                        ElementState::Released => {
                            // Classic Mac OS WaitNextEvent masks out keyUp by default; SPT ignores keyUp
                            // and would otherwise waste an entire extra render pass per keystroke.
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        let cur = self.host.frame_seq.load(Ordering::Acquire);
        if cur != self.last_frame_seq {
            self.queue_redraw();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let mut game_dir: Option<PathBuf> = None;
    let mut skip_movies = false;
    let mut verbose = false;
    let mut require_import = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--game-dir" => {
                i += 1;
                game_dir = args.get(i).map(PathBuf::from);
            }
            "--skip-movies" => skip_movies = true,
            "--verbose" => verbose = true,
            "--import" | "--require-import" => require_import = true,
            _ => {}
        }
        i += 1;
    }

    let user_data_root = resolve_user_data_dir();
    init_log_file(&user_data_root);
    std::panic::set_hook(Box::new(|info| {
        log_line(&format!("[PANIC] {info}"));
    }));
    log_line(&format!(
        "[SPT] Launching (cwd={:?}, exe={:?}, cmde_cli={:?}, args={:?})",
        env::current_dir().ok(),
        env::current_exe().ok(),
        importer::find_cmde_cli(),
        args
    ));

    let disc_root = match find_game_disc_root(game_dir, &user_data_root, require_import) {
        Some(dir) => dir,
        None => {
            log_line("[SPT] Game assets not yet imported; launching first-run CMDE importer.");
            match importer::run_first_run_importer(&user_data_root) {
                Some(dir) => {
                    log_line(&format!("[SPT] Imported game assets into {}", dir.display()));
                    dir
                }
                None => {
                    log_line("[SPT] User exited first-run importer.");
                    return Ok(());
                }
            }
        }
    };
    let spt_path = disc_root
        .join("HD")
        .join("SpongeBob SquarePants Typing")
        .join("mac")
        .join("SPT");

    let raw = fs::read(&spt_path)?;
    let img = Arc::new(PefFile::parse(raw)?.instantiate()?);
    let rsrc = load_spt_rsrc(&spt_path);
    let initial_filter = load_saved_filter(&user_data_root);
    let guest_user_data = user_data_root.clone();

    let host = HostBridge::new();
    let _audio_stream = audio_out::start_audio(host.clone());
    log_line(&format!(
        "[Audio] CoreAudio stream active: {}",
        _audio_stream.is_some()
    ));

    let event_loop: EventLoop<UserEvent> = EventLoop::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();

    let proxy_for_frame = proxy.clone();
    host.set_frame_callback(move || {
        let _ = proxy_for_frame.send_event(UserEvent::FrameReady);
    });

    let proxy_for_print = proxy.clone();
    host.set_print_callback(move |job| {
        let _ = proxy_for_print.send_event(UserEvent::PrintJob(job));
    });

    let main_addr = img
        .main_code_addr
        .ok_or("PEF image has no Main entry point")?;

    let mut app = SptApp {
        host,
        proxy,
        disc_root: disc_root.clone(),
        user_data_root,
        initial_filter,
        pending_guest: Some(GuestLaunchConfig {
            img,
            rsrc,
            disc_root,
            user_data_root: guest_user_data,
            main_addr,
            skip_movies,
            verbose,
        }),
        window: None,
        metal: None,
        surface: None,
        local_fb: vec![0u32; (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize)],
        modifiers: ModifiersState::empty(),
        cursor_inside: true,
        last_frame_seq: 0,
        redraw_queued: false,
        guest_exited: false,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

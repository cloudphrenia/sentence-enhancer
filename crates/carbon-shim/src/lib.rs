pub mod audio;
mod bink;
pub mod fast_blit;
mod font;
mod fs;
pub mod host;
mod memory;
mod miles;
mod print;
mod qd;
mod rsrc;
mod system;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use pef::ResourceFork;
use ppc_runtime::{CpuState, GuestMemory, ImportHandler, RuntimeError};

pub use bink::BinkState;
pub use fast_blit::register_fast_hooks;
pub use fs::FileManager;
pub use host::{HostBridge, HostEvent, PrintJob, PrintedPage};
pub use miles::MilesState;
pub use print::PrintState;
pub use qd::{QuickDrawState, SCREEN_HEIGHT, SCREEN_WIDTH};

#[derive(Debug, Clone, Copy)]
pub enum ScriptedAction {
    Move(i16, i16),
    Click(i16, i16),
    Key(u8, u8),
}

pub struct CarbonShim {
    pub start_time: Instant,
    pub mem_error: i16,
    pub res_error: i16,
    pub res_load: bool,
    pub cur_res_file: i16,
    pub app_rsrc: ResourceFork,
    /// Cached guest Handle per loaded resource `(rtype, id)` so repeated `Get1Resource` returns the same handle.
    pub loaded_resources: HashMap<([u8; 4], i16), u32>,
    pub fs: FileManager,
    pub qd: QuickDrawState,
    pub print: PrintState,
    pub miles: MilesState,
    pub bink: BinkState,
    pub host: Arc<HostBridge>,
    pub interactive: bool,
    pub skip_bink_movies: bool,
    pub log_all_calls: bool,
    pub log_qd: bool,
    pub stub_unimplemented: bool,
    pub call_count: usize,
    pub max_calls: Option<usize>,
    pub dump_ppm_path: Option<PathBuf>,
    pub scripted_actions: Vec<(usize, ScriptedAction)>,
    /// Optional virtual microseconds added on each `WaitNextEvent` call (for headless testing).
    pub headless_frame_us: u64,
    pub virtual_us: u64,
    /// Counts active I/O and drawing operations so `WaitNextEvent` never sleeps mid-transition.
    pub activity_count: usize,
    pub last_wne_activity: usize,
}

impl CarbonShim {
    pub fn new(app_rsrc: ResourceFork, game_disc_root: PathBuf, user_data_root: PathBuf) -> Self {
        Self::with_host(app_rsrc, game_disc_root, user_data_root, HostBridge::new())
    }

    pub fn with_host(
        app_rsrc: ResourceFork,
        game_disc_root: PathBuf,
        user_data_root: PathBuf,
        host: Arc<HostBridge>,
    ) -> Self {
        Self {
            start_time: Instant::now(),
            mem_error: 0,
            res_error: 0,
            res_load: true,
            cur_res_file: 1, // App resource file refnum
            app_rsrc,
            loaded_resources: HashMap::new(),
            fs: FileManager::new(game_disc_root, user_data_root),
            qd: QuickDrawState::default(),
            print: PrintState::default(),
            miles: MilesState::default(),
            bink: BinkState::default(),
            host,
            interactive: false,
            skip_bink_movies: true,
            log_all_calls: true,
            log_qd: false,
            stub_unimplemented: false,
            call_count: 0,
            max_calls: None,
            dump_ppm_path: None,
            scripted_actions: Vec::new(),
            headless_frame_us: 0,
            virtual_us: 0,
            activity_count: 0,
            last_wne_activity: 0,
        }
    }

    pub fn elapsed_us(&self) -> u64 {
        (self.start_time.elapsed().as_micros() as u64).wrapping_add(self.virtual_us)
    }
}

impl ImportHandler for CarbonShim {
    fn call_import(
        &mut self,
        import_index: usize,
        library: &str,
        symbol: &str,
        cpu: &mut CpuState,
        mem: &mut GuestMemory,
    ) -> Result<(), RuntimeError> {
        self.host.record_import_enter(symbol);
        let res = self.call_import_inner(import_index, library, symbol, cpu, mem);
        self.host.record_import_exit();
        res
    }
}

impl CarbonShim {
    fn call_import_inner(
        &mut self,
        import_index: usize,
        library: &str,
        symbol: &str,
        cpu: &mut CpuState,
        mem: &mut GuestMemory,
    ) -> Result<(), RuntimeError> {
        self.call_count += 1;
        while let Some(&(at, act)) = self.scripted_actions.first() {
            if self.call_count >= at {
                self.scripted_actions.remove(0);
                match act {
                    ScriptedAction::Move(x, y) => {
                        eprintln!("  [SCRIPT #{:05}] Move({x}, {y})", self.call_count);
                        self.host.set_mouse_pos(x as i32, y as i32);
                    }
                    ScriptedAction::Click(x, y) => {
                        eprintln!("  [SCRIPT #{:05}] Click({x}, {y})", self.call_count);
                        self.host.set_mouse_pos(x as i32, y as i32);
                        self.host.push_event(HostEvent::MouseDown { x, y, modifiers: 0 });
                        self.host.push_event(HostEvent::MouseUp { x, y, modifiers: 0 });
                    }
                    ScriptedAction::Key(ch, kc) => {
                        eprintln!("  [SCRIPT #{:05}] Key(ch=0x{ch:02x}, kc=0x{kc:02x})", self.call_count);
                        self.host.push_event(HostEvent::KeyDown {
                            mac_char: ch,
                            mac_keycode: kc,
                            modifiers: 0,
                            auto_key: false,
                        });
                    }
                }
            } else {
                break;
            }
        }
        if let Some(limit) = self.max_calls {
            if self.call_count > limit {
                if let Some(ref p) = self.dump_ppm_path {
                    let _ = self.qd.dump_screen_ppm(mem, p);
                    eprintln!(
                        "  [QD] Dumped 800x600 screen framebuffer to {} (draws={}, flushes={})",
                        p.display(),
                        self.qd.draw_count,
                        self.qd.flush_count
                    );
                }
                return Err(RuntimeError::Custom(format!(
                    "reached max import call limit ({limit})"
                )));
            }
        }

        if self.log_all_calls && symbol != "SetEntryColor" {
            eprintln!(
                "[#{:04}] {library}::{symbol}(r3=0x{:x}, r4=0x{:x}, r5=0x{:x}, r6=0x{:x})",
                self.call_count, cpu.r[3], cpu.r[4], cpu.r[5], cpu.r[6]
            );
        }

        if library == "CarbonLib" {
            if let Some(res) = memory::dispatch(self, symbol, cpu, mem) {
                return res;
            }
            if let Some(res) = fs::dispatch(self, symbol, cpu, mem) {
                self.activity_count = self.activity_count.wrapping_add(1);
                return res;
            }
            if let Some(res) = qd::dispatch(self, symbol, cpu, mem) {
                return res;
            }
            if let Some(res) = print::dispatch(self, symbol, cpu, mem) {
                return res;
            }
            if let Some(res) = system::dispatch(self, symbol, cpu, mem) {
                return res;
            }
            if let Some(res) = rsrc::dispatch(self, symbol, cpu, mem) {
                return res;
            }
        } else if library == "Miles Carbon Library" {
            if let Some(res) = miles::dispatch(self, symbol, cpu, mem) {
                return res;
            }
        } else if library == "BinkCarbonLibrary" {
            if let Some(res) = bink::dispatch(self, symbol, cpu, mem) {
                return res;
            }
        }

        if self.stub_unimplemented {
            eprintln!(
                "  [STUB #{import_index}] {library}::{symbol} -> returning 0"
            );
            cpu.r[3] = 0;
            return Ok(());
        }

        Err(RuntimeError::UnimplementedImport {
            library: library.to_string(),
            symbol: symbol.to_string(),
        })
    }
}

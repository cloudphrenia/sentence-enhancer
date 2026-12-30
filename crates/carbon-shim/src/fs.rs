use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::CarbonShim;

// Classic Mac OS File Manager error codes
pub const NO_ERR: i16 = 0;
pub const NSV_ERR: i16 = -35; // no such volume
pub const IO_ERR: i16 = -36;
pub const EOF_ERR: i16 = -39;
pub const POS_ERR: i16 = -40;
pub const FNF_ERR: i16 = -43; // file not found
pub const WPR_ERR: i16 = -44; // hardware volume lock
pub const DUP_FN_ERR: i16 = -48; // duplicate filename
pub const PARAM_ERR: i16 = -50;
pub const RF_NUM_ERR: i16 = -51; // bad refNum
pub const DIR_NF_ERR: i16 = -120; // directory not found

const MAC_EPOCH_OFFSET: u64 = 2_082_844_800;

pub const VOL_HD: i16 = -1;
pub const VOL_CD: i16 = -2;
pub const VOL_USER: i16 = -3;
pub const ROOT_DIR_ID: i32 = 2;

struct OpenFile {
    file: File,
    writable: bool,
}

#[derive(Debug, Clone)]
pub struct FsNode {
    pub vref: i16,
    pub dir_id: i32,
    pub parent_id: i32,
    pub host_path: PathBuf,
}

pub struct FileManager {
    pub cd_root: PathBuf,
    pub hd_root: PathBuf,
    pub user_root: PathBuf,
    pub prefs_root: PathBuf,
    pub shared_root: PathBuf,
    /// Current default working directory (HGetVol / HSetVol).
    pub cur_vref: i16,
    pub cur_dir_id: i32,
    /// Map `(vref, dir_id) -> host PathBuf`.
    dir_map: HashMap<(i16, i32), PathBuf>,
    path_to_id: HashMap<(i16, PathBuf), i32>,
    next_dir_id: i32,
    /// Open file descriptors keyed by Classic Mac `refNum` (`>= 100`).
    open_files: HashMap<i16, OpenFile>,
    next_refnum: i16,
    /// Opaque FSRef table keyed by node ID.
    fsrefs: HashMap<u32, FsNode>,
    next_fsref_id: u32,
}

impl FileManager {
    pub fn new(game_disc_root: PathBuf, user_data_root: PathBuf) -> Self {
        let cd_root = fs::canonicalize(&game_disc_root).unwrap_or(game_disc_root);
        let hd_root = cd_root.join("HD");
        let _ = fs::create_dir_all(&user_data_root);
        let user_root = fs::canonicalize(&user_data_root).unwrap_or(user_data_root);
        let prefs_root = user_root.join("Preferences");
        let shared_root = user_root.join("Shared");
        let _ = fs::create_dir_all(&prefs_root);
        let _ = fs::create_dir_all(&shared_root);

        // Seed `TLC Launcher/launch.xml` into Shared User Data if not already present,
        // mirroring what TLCLauncher writes before invoking SPT.
        let tlc_launcher_dir = shared_root
            .join("The Learning Company")
            .join("SpongeBob SquarePants Typing")
            .join("TLC Launcher");
        let _ = fs::create_dir_all(&tlc_launcher_dir);
        let dst_launch = tlc_launcher_dir.join("launch.xml");
        if !dst_launch.exists() {
            let launch_xml = "<?xml version=\"1.0\" standalone=\"yes\"?>\r\n<launcher>\r\n  <command>play</command>\r\n  <user>\r\n    <name>Player</name>\r\n  </user>\r\n</launcher>\r\n";
            let _ = fs::write(&dst_launch, launch_xml);
        }

        let mut fm = Self {
            cd_root: cd_root.clone(),
            hd_root: hd_root.clone(),
            user_root: user_root.clone(),
            prefs_root: prefs_root.clone(),
            shared_root: shared_root.clone(),
            cur_vref: VOL_HD,
            cur_dir_id: ROOT_DIR_ID,
            dir_map: HashMap::new(),
            path_to_id: HashMap::new(),
            next_dir_id: 100,
            open_files: HashMap::new(),
            next_refnum: 100,
            fsrefs: HashMap::new(),
            next_fsref_id: 1,
        };

        // Register volume roots (dirID = 2).
        fm.register_fixed_dir(VOL_HD, ROOT_DIR_ID, hd_root.clone());
        fm.register_fixed_dir(VOL_CD, ROOT_DIR_ID, cd_root.clone());
        fm.register_fixed_dir(VOL_USER, ROOT_DIR_ID, user_root.clone());

        // Default working directory = `SpongeBob SquarePants Typing/mac/` (where SPT lives).
        let app_dir = hd_root.join("SpongeBob SquarePants Typing").join("mac");
        if app_dir.is_dir() {
            let id = fm.intern_dir(VOL_HD, &app_dir);
            fm.cur_vref = VOL_HD;
            fm.cur_dir_id = id;
        }

        fm
    }

    fn register_fixed_dir(&mut self, vref: i16, id: i32, path: PathBuf) {
        self.dir_map.insert((vref, id), path.clone());
        self.path_to_id.insert((vref, path), id);
    }

    pub fn intern_dir(&mut self, vref: i16, path: &Path) -> i32 {
        let norm = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(&id) = self.path_to_id.get(&(vref, norm.clone())) {
            return id;
        }
        let id = self.next_dir_id;
        self.next_dir_id += 1;
        self.dir_map.insert((vref, id), norm.clone());
        self.path_to_id.insert((vref, norm), id);
        id
    }

    pub fn dir_path(&self, vref: i16, dir_id: i32) -> Option<PathBuf> {
        let v = if vref == 0 { self.cur_vref } else { vref };
        let d = if dir_id == 0 {
            if vref == 0 || vref == self.cur_vref {
                self.cur_dir_id
            } else {
                ROOT_DIR_ID
            }
        } else {
            dir_id
        };
        self.dir_map.get(&(v, d)).cloned()
    }

    pub fn volume_root(&self, vref: i16) -> Option<(&'static str, &Path)> {
        match vref {
            VOL_HD => Some(("Macintosh HD", &self.hd_root)),
            VOL_CD => Some(("SpongeBob Typing", &self.cd_root)),
            VOL_USER => Some(("UserData", &self.user_root)),
            _ => None,
        }
    }

    pub fn volume_by_name(&self, name: &str) -> Option<i16> {
        let lower = name.to_ascii_lowercase();
        if lower == "macintosh hd" || lower == "hd" {
            Some(VOL_HD)
        } else if lower == "spongebob typing" || lower == "spongebob squarepants typing" {
            Some(VOL_CD)
        } else if lower == "userdata" || lower == "shared" {
            Some(VOL_USER)
        } else {
            None
        }
    }

    /// Resolve a Classic Mac `(vRefNum, dirID, HFS name)` to `(resolved_vref, host_path)`.
    pub fn resolve_hfs_path(&mut self, vref: i16, dir_id: i32, hfs_name: &str) -> Option<(i16, PathBuf)> {
        let trimmed = hfs_name;
        if trimmed.is_empty() {
            let v = if vref == 0 { self.cur_vref } else { vref };
            let p = self.dir_path(v, dir_id)?;
            return Some((v, p));
        }

        // Handle full HFS path `VolName:dir:file` (contains ':' and does not start with ':')
        let (mut cur_vref, mut cur_path, rel_part): (i16, PathBuf, &str) =
            if let Some(colon) = trimmed.find(':') {
                if colon > 0 {
                    let vol_name = &trimmed[..colon];
                    let rest = &trimmed[colon + 1..];
                    if let Some(v) = self.volume_by_name(vol_name) {
                        let root = self.volume_root(v)?.1.to_path_buf();
                        (v, root, rest)
                    } else {
                        // Treat as relative if first segment isn't a known volume
                        let v = if vref == 0 { self.cur_vref } else { vref };
                        let p = self.dir_path(v, dir_id)?;
                        (v, p, trimmed)
                    }
                } else {
                    // Starts with ':' -> relative to (vref, dir_id)
                    let v = if vref == 0 { self.cur_vref } else { vref };
                    let p = self.dir_path(v, dir_id)?;
                    (v, p, &trimmed[1..])
                }
            } else {
                // Single path component in (vref, dir_id)
                let v = if vref == 0 { self.cur_vref } else { vref };
                let p = self.dir_path(v, dir_id)?;
                (v, p, trimmed)
            };

        if rel_part.is_empty() {
            return Some((cur_vref, cur_path));
        }

        // Split HFS components on ':'. An empty segment between colons (e.g. `::foo`) means parent directory!
        let parts: Vec<&str> = rel_part.split(':').collect();
        for (i, &seg) in parts.iter().enumerate() {
            if seg.is_empty() {
                // Trailing colon (e.g. "data:") just indicates directory; intermediate empty segment means `..`
                if i + 1 < parts.len() {
                    if let Some(parent) = cur_path.parent() {
                        // Don't escape above volume root unless inside HD/CD tree
                        cur_path = parent.to_path_buf();
                    }
                }
            } else {
                cur_path = find_child_ci(&cur_path, seg);
            }
        }

        // If a relative path on HD walked up into cd_root/data, switch vref cleanly if appropriate.
        if cur_path.starts_with(&self.cd_root) && !cur_path.starts_with(&self.hd_root) {
            cur_vref = VOL_CD;
        }
        Some((cur_vref, cur_path))
    }

    pub fn parent_dir_id(&mut self, vref: i16, path: &Path) -> i32 {
        let Some((_, root)) = self.volume_root(vref) else {
            return ROOT_DIR_ID;
        };
        let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let p_canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if p_canon == root_canon {
            return 1; // Mac OS parent of root dirID 2 is 1 (fsRtParID)
        }
        if let Some(parent) = p_canon.parent() {
            if parent == root_canon {
                return ROOT_DIR_ID;
            }
            return self.intern_dir(vref, parent);
        }
        ROOT_DIR_ID
    }

    pub fn open_file(&mut self, path: &Path, perm: i8) -> Result<i16, i16> {
        if !path.is_file() {
            return Err(FNF_ERR);
        }
        let want_write = perm == 2 || perm == 3 || perm == 4;
        let (file, actual_writable) = if want_write {
            match OpenOptions::new().read(true).write(true).open(path) {
                Ok(f) => (f, true),
                Err(_) => (File::open(path).map_err(|_| FNF_ERR)?, false),
            }
        } else {
            (File::open(path).map_err(|_| FNF_ERR)?, false)
        };

        let refnum = self.next_refnum;
        self.next_refnum = self.next_refnum.wrapping_add(1);
        if self.next_refnum < 100 {
            self.next_refnum = 100;
        }
        self.open_files.insert(
            refnum,
            OpenFile {
                file,
                writable: actual_writable,
            },
        );
        Ok(refnum)
    }

    pub fn make_fsref(&mut self, vref: i16, path: &Path) -> u32 {
        let dir_id = self.intern_dir(vref, path);
        let parent_id = self.parent_dir_id(vref, path);
        let id = self.next_fsref_id;
        self.next_fsref_id += 1;
        self.fsrefs.insert(
            id,
            FsNode {
                vref,
                dir_id,
                parent_id,
                host_path: path.to_path_buf(),
            },
        );
        id
    }

    pub fn get_fsref(&self, id: u32) -> Option<&FsNode> {
        self.fsrefs.get(&id)
    }
}

fn find_child_ci(dir: &Path, name: &str) -> PathBuf {
    let direct = dir.join(name);
    if direct.exists() {
        return direct;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        let target = name.to_ascii_lowercase();
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().to_ascii_lowercase() == target {
                return entry.path();
            }
        }
    }
    direct
}

fn write_pstr(mem: &mut GuestMemory, addr: u32, s: &str, max_len: usize) {
    if addr == 0 {
        return;
    }
    let bytes = s.as_bytes();
    let len = bytes.len().min(max_len).min(255);
    mem.write_u8(addr, len as u8);
    if len > 0 {
        let _ = mem.write_slice(addr.wrapping_add(1), &bytes[..len]);
    }
}

fn mac_timestamp(meta: &fs::Metadata) -> u32 {
    let secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    secs.wrapping_add(MAC_EPOCH_OFFSET) as u32
}

fn write_fsref(mem: &mut GuestMemory, addr: u32, id: u32) {
    if addr == 0 {
        return;
    }
    let mut buf = [0u8; 80];
    buf[0..4].copy_from_slice(b"FSRE");
    buf[4..8].copy_from_slice(&id.to_be_bytes());
    let _ = mem.write_slice(addr, &buf);
}

fn read_fsref_id(mem: &GuestMemory, addr: u32) -> Option<u32> {
    if addr == 0 {
        return None;
    }
    let s = mem.read_slice(addr, 8).ok()?;
    if &s[0..4] != b"FSRE" {
        return None;
    }
    Some(u32::from_be_bytes(s[4..8].try_into().unwrap()))
}

fn pb_set_result(mem: &mut GuestMemory, pb: u32, err: i16) -> u32 {
    if pb != 0 {
        mem.write_u16(pb.wrapping_add(16), err as u16);
    }
    err as i32 as u32
}

pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        "HGetVol" => {
            // OSErr HGetVol(StringPtr volName, short *vRefNum, long *dirID)
            let name_ptr = cpu.r[3];
            let vref_ptr = cpu.r[4];
            let dir_ptr = cpu.r[5];
            let vref = shim.fs.cur_vref;
            let dir_id = shim.fs.cur_dir_id;
            if let Some((vname, _)) = shim.fs.volume_root(vref) {
                write_pstr(mem, name_ptr, vname, 27);
            }
            if vref_ptr != 0 {
                mem.write_u16(vref_ptr, vref as u16);
            }
            if dir_ptr != 0 {
                mem.write_u32(dir_ptr, dir_id as u32);
            }
            cpu.r[3] = NO_ERR as i32 as u32;
            Ok(())
        }
        "HSetVol" => {
            // OSErr HSetVol(ConstStr63Param volName, short vRefNum, long dirID)
            let name_ptr = cpu.r[3];
            let vref = cpu.r[4] as i16;
            let dir_id = cpu.r[5] as i32;
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            if let Some((rv, path)) = shim.fs.resolve_hfs_path(vref, dir_id, &name) {
                if path.is_dir() {
                    let id = shim.fs.intern_dir(rv, &path);
                    shim.fs.cur_vref = rv;
                    shim.fs.cur_dir_id = id;
                    cpu.r[3] = NO_ERR as i32 as u32;
                } else {
                    cpu.r[3] = DIR_NF_ERR as i32 as u32;
                }
            } else {
                cpu.r[3] = NSV_ERR as i32 as u32;
            }
            Ok(())
        }
        "FindFolder" => {
            // OSErr FindFolder(short vRefNum, OSType folderType, Boolean createFolder, short *foundVRefNum, long *foundDirID)
            let folder_type = cpu.r[4].to_be_bytes();
            let vref_out = cpu.r[6];
            let dir_out = cpu.r[7];
            let (vref, target_path) = match &folder_type {
                b"sdat" => (VOL_USER, shim.fs.shared_root.clone()),
                b"pref" | b"asup" | b"docs" | b"temp" | b"cusr" => (VOL_USER, shim.fs.prefs_root.clone()),
                _ => (VOL_USER, shim.fs.shared_root.clone()),
            };
            let _ = fs::create_dir_all(&target_path);
            let dir_id = shim.fs.intern_dir(vref, &target_path);
            eprintln!(
                "  [FS] FindFolder('{}') -> vRef={} dirID={} ({})",
                String::from_utf8_lossy(&folder_type),
                vref,
                dir_id,
                target_path.display()
            );
            if vref_out != 0 {
                mem.write_u16(vref_out, vref as u16);
            }
            if dir_out != 0 {
                mem.write_u32(dir_out, dir_id as u32);
            }
            cpu.r[3] = NO_ERR as i32 as u32;
            Ok(())
        }
        "FSFindFolder" => {
            // OSErr FSFindFolder(short vRefNum, OSType folderType, Boolean createFolder, FSRef *foundRef)
            let folder_type = cpu.r[4].to_be_bytes();
            let fsref_out = cpu.r[6];
            let (vref, target_path) = match &folder_type {
                b"sdat" => (VOL_USER, shim.fs.shared_root.clone()),
                b"pref" | b"asup" | b"docs" | b"temp" | b"cusr" => (VOL_USER, shim.fs.prefs_root.clone()),
                _ => (VOL_USER, shim.fs.shared_root.clone()),
            };
            let _ = fs::create_dir_all(&target_path);
            let id = shim.fs.make_fsref(vref, &target_path);
            write_fsref(mem, fsref_out, id);
            cpu.r[3] = NO_ERR as i32 as u32;
            Ok(())
        }
        "FSMakeFSSpec" => {
            // OSErr FSMakeFSSpec(short vRefNum, long dirID, ConstStr255Param fileName, FSSpec *spec)
            let vref = cpu.r[3] as i16;
            let dir_id = cpu.r[4] as i32;
            let name_ptr = cpu.r[5];
            let spec_ptr = cpu.r[6];
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            let Some((rv, resolved)) = shim.fs.resolve_hfs_path(vref, dir_id, &name) else {
                cpu.r[3] = NSV_ERR as i32 as u32;
                return Some(Ok(()));
            };
            let parent_id = shim.fs.parent_dir_id(rv, &resolved);
            let leaf = if parent_id == 1 {
                shim.fs
                    .volume_root(rv)
                    .map(|(n, _)| n.to_string())
                    .unwrap_or_default()
            } else {
                resolved
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            if spec_ptr != 0 {
                mem.write_u16(spec_ptr, rv as u16);
                mem.write_u32(spec_ptr.wrapping_add(2), parent_id as u32);
                write_pstr(mem, spec_ptr.wrapping_add(6), &leaf, 63);
            }
            let err = if resolved.exists() { NO_ERR } else { FNF_ERR };
            eprintln!("  [FS] FSMakeFSSpec({name:?}) -> {} (err={err})", resolved.display());
            cpu.r[3] = err as i32 as u32;
            Ok(())
        }
        "FSpMakeFSRef" => {
            // OSErr FSpMakeFSRef(const FSSpec *source, FSRef *newRef)
            let spec_ptr = cpu.r[3];
            let fsref_out = cpu.r[4];
            let vref = mem.read_i16(spec_ptr);
            let par_id = mem.read_u32(spec_ptr.wrapping_add(2)) as i32;
            let name = mem.read_pstr(spec_ptr.wrapping_add(6));
            if let Some((rv, resolved)) = shim.fs.resolve_hfs_path(vref, par_id, &name) {
                if resolved.exists() {
                    let id = shim.fs.make_fsref(rv, &resolved);
                    write_fsref(mem, fsref_out, id);
                    cpu.r[3] = NO_ERR as i32 as u32;
                } else {
                    cpu.r[3] = FNF_ERR as i32 as u32;
                }
            } else {
                cpu.r[3] = FNF_ERR as i32 as u32;
            }
            Ok(())
        }
        "ResolveAliasFile" => {
            // OSErr ResolveAliasFile(FSSpec *theSpec, Boolean resolveAliasChains, Boolean *targetIsFolder, Boolean *wasAliased)
            let spec_ptr = cpu.r[3];
            let is_folder_ptr = cpu.r[5];
            let was_aliased_ptr = cpu.r[6];
            let vref = mem.read_i16(spec_ptr);
            let par_id = mem.read_u32(spec_ptr.wrapping_add(2)) as i32;
            let name = mem.read_pstr(spec_ptr.wrapping_add(6));
            if let Some((_, resolved)) = shim.fs.resolve_hfs_path(vref, par_id, &name) {
                if resolved.exists() {
                    if is_folder_ptr != 0 {
                        mem.write_u8(is_folder_ptr, if resolved.is_dir() { 1 } else { 0 });
                    }
                    if was_aliased_ptr != 0 {
                        mem.write_u8(was_aliased_ptr, 0);
                    }
                    cpu.r[3] = NO_ERR as i32 as u32;
                } else {
                    cpu.r[3] = FNF_ERR as i32 as u32;
                }
            } else {
                cpu.r[3] = FNF_ERR as i32 as u32;
            }
            Ok(())
        }
        "PBHGetVInfoSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let vol_index = mem.read_i16(pb.wrapping_add(28));
            let target_vref = if vol_index > 0 {
                match vol_index {
                    1 => Some(VOL_HD),
                    2 => Some(VOL_CD),
                    3 => Some(VOL_USER),
                    _ => None,
                }
            } else if vol_index < 0 && name_ptr != 0 {
                let s = mem.read_pstr(name_ptr);
                let vname = s.split(':').next().unwrap_or("");
                shim.fs.volume_by_name(vname).or(Some(if in_vref == 0 { shim.fs.cur_vref } else { in_vref }))
            } else {
                Some(if in_vref == 0 { shim.fs.cur_vref } else { in_vref })
            };

            let Some(vref) = target_vref else {
                cpu.r[3] = pb_set_result(mem, pb, NSV_ERR);
                return Some(Ok(()));
            };
            let Some((vname, _)) = shim.fs.volume_root(vref) else {
                cpu.r[3] = pb_set_result(mem, pb, NSV_ERR);
                return Some(Ok(()));
            };
            if name_ptr != 0 {
                write_pstr(mem, name_ptr, vname, 27);
            }
            mem.write_u16(pb.wrapping_add(22), vref as u16);
            mem.write_u16(pb.wrapping_add(38), 0); // ioVAtrb
            mem.write_u16(pb.wrapping_add(40), 100); // ioVNmFls
            mem.write_u16(pb.wrapping_add(46), 65535); // ioVNmAlBlks
            mem.write_u32(pb.wrapping_add(48), 4096); // ioVAlBlkSiz
            mem.write_u32(pb.wrapping_add(52), 4096); // ioVClpSiz
            mem.write_u16(pb.wrapping_add(62), 32768); // ioVFrBlk
            mem.write_u16(pb.wrapping_add(64), 0x4244); // ioVSigWord ('BD' HFS)
            eprintln!("  [FS] PBHGetVInfoSync(idx={vol_index}, in_vref={in_vref}) -> {vname:?} (vRef={vref})");
            cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
            Ok(())
        }
        "PBXGetVolInfoSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let vol_index = mem.read_i16(pb.wrapping_add(28));
            let target_vref = if vol_index > 0 {
                match vol_index {
                    1 => Some(VOL_HD),
                    2 => Some(VOL_CD),
                    _ => None,
                }
            } else {
                Some(if in_vref == 0 { shim.fs.cur_vref } else { in_vref })
            };
            let Some(vref) = target_vref else {
                cpu.r[3] = pb_set_result(mem, pb, NSV_ERR);
                return Some(Ok(()));
            };
            let Some((vname, _)) = shim.fs.volume_root(vref) else {
                cpu.r[3] = pb_set_result(mem, pb, NSV_ERR);
                return Some(Ok(()));
            };
            if name_ptr != 0 {
                write_pstr(mem, name_ptr, vname, 27);
            }
            mem.write_u16(pb.wrapping_add(22), vref as u16);
            mem.write_u32(pb.wrapping_add(48), 4096);
            mem.write_u64(pb.wrapping_add(100), 1024 * 1024 * 1024);
            mem.write_u64(pb.wrapping_add(108), 512 * 1024 * 1024);
            cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
            Ok(())
        }
        "PBGetCatInfoSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let dir_index = mem.read_i16(pb.wrapping_add(28));
            let in_dir_id = mem.read_u32(pb.wrapping_add(48)) as i32;
            let in_name = if name_ptr != 0 && dir_index == 0 {
                mem.read_pstr(name_ptr)
            } else {
                String::new()
            };

            let resolved_opt: Option<(i16, PathBuf)> = if dir_index < 0 {
                let v = if in_vref == 0 { shim.fs.cur_vref } else { in_vref };
                shim.fs.dir_path(v, in_dir_id).map(|p| (v, p))
            } else if dir_index > 0 {
                let v = if in_vref == 0 { shim.fs.cur_vref } else { in_vref };
                if let Some(dir_p) = shim.fs.dir_path(v, in_dir_id) {
                    let mut entries: Vec<PathBuf> = fs::read_dir(&dir_p)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .map(|n| !n.to_string_lossy().starts_with('.'))
                                .unwrap_or(false)
                        })
                        .collect();
                    entries.sort();
                    entries.get((dir_index - 1) as usize).cloned().map(|p| (v, p))
                } else {
                    None
                }
            } else {
                shim.fs.resolve_hfs_path(in_vref, in_dir_id, &in_name)
            };

            let Some((rv, path)) = resolved_opt else {
                cpu.r[3] = pb_set_result(mem, pb, FNF_ERR);
                return Some(Ok(()));
            };

            let Ok(meta) = fs::metadata(&path) else {
                eprintln!(
                    "  [FS] PBGetCatInfoSync(vRef={in_vref}, dirID={in_dir_id}, idx={dir_index}, name={in_name:?}) -> fnfErr ({})",
                    path.display()
                );
                cpu.r[3] = pb_set_result(mem, pb, FNF_ERR);
                return Some(Ok(()));
            };

            // Populate name if requested (dir_index != 0)
            if dir_index != 0 && name_ptr != 0 {
                let display_name = if shim.fs.parent_dir_id(rv, &path) == 1 {
                    shim.fs
                        .volume_root(rv)
                        .map(|(n, _)| n.to_string())
                        .unwrap_or_else(|| "Macintosh HD".to_string())
                } else {
                    path.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                write_pstr(mem, name_ptr, &display_name, 63);
            }

            mem.write_u16(pb.wrapping_add(22), rv as u16);
            let ts = mac_timestamp(&meta);
            let par_id = shim.fs.parent_dir_id(rv, &path);

            if meta.is_dir() {
                let my_id = shim.fs.intern_dir(rv, &path);
                let num_items = fs::read_dir(&path)
                    .map(|rd| rd.flatten().count() as u16)
                    .unwrap_or(0);
                mem.write_u8(pb.wrapping_add(30), 0x10); // ioFlAttrib: directory bit
                mem.write_u32(pb.wrapping_add(48), my_id as u32); // ioDrDirID
                mem.write_u16(pb.wrapping_add(52), num_items); // ioDrNmFls
                mem.write_u32(pb.wrapping_add(72), ts); // ioDrCrDat
                mem.write_u32(pb.wrapping_add(76), ts); // ioDrMdDat
                mem.write_u32(pb.wrapping_add(100), par_id as u32); // ioDrParID
            } else {
                let len = meta.len().min(i32::MAX as u64) as u32;
                let file_id = shim.fs.intern_dir(rv, &path);
                mem.write_u8(pb.wrapping_add(30), 0x00); // file
                mem.write_u32(pb.wrapping_add(32), u32::from_be_bytes(*b"TEXT"));
                mem.write_u32(pb.wrapping_add(36), u32::from_be_bytes(*b"SPTT"));
                mem.write_u32(pb.wrapping_add(48), file_id as u32);
                mem.write_u32(pb.wrapping_add(54), len); // ioFlLgLen
                mem.write_u32(pb.wrapping_add(58), len); // ioFlPyLen
                mem.write_u32(pb.wrapping_add(64), 0); // ioFlRLgLen
                mem.write_u32(pb.wrapping_add(72), ts);
                mem.write_u32(pb.wrapping_add(76), ts);
                mem.write_u32(pb.wrapping_add(100), par_id as u32); // ioFlParID
            }
            eprintln!(
                "  [FS] PBGetCatInfoSync(vRef={in_vref}, dirID={in_dir_id}, idx={dir_index}, name={in_name:?}) -> OK ({}, dir={})",
                path.display(),
                meta.is_dir()
            );
            cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
            Ok(())
        }
        "PBHGetFInfoSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let in_dir_id = mem.read_u32(pb.wrapping_add(48)) as i32;
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            if let Some((_, path)) = shim.fs.resolve_hfs_path(in_vref, in_dir_id, &name) {
                if let Ok(meta) = fs::metadata(&path) {
                    if meta.is_file() {
                        let len = meta.len().min(i32::MAX as u64) as u32;
                        let ts = mac_timestamp(&meta);
                        mem.write_u8(pb.wrapping_add(30), 0);
                        mem.write_u32(pb.wrapping_add(32), u32::from_be_bytes(*b"TEXT"));
                        mem.write_u32(pb.wrapping_add(36), u32::from_be_bytes(*b"SPTT"));
                        mem.write_u32(pb.wrapping_add(54), len);
                        mem.write_u32(pb.wrapping_add(58), len);
                        mem.write_u32(pb.wrapping_add(72), ts);
                        mem.write_u32(pb.wrapping_add(76), ts);
                        cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
                        return Some(Ok(()));
                    }
                }
            }
            cpu.r[3] = pb_set_result(mem, pb, FNF_ERR);
            Ok(())
        }
        "PBHSetFInfoSync" | "PBSetCatInfoSync" => {
            let pb = cpu.r[3];
            cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
            Ok(())
        }
        "PBHOpenDFSync" | "PBHOpenDFAsync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let perm = mem.read_u8(pb.wrapping_add(27)) as i8;
            let in_dir_id = mem.read_u32(pb.wrapping_add(48)) as i32;
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            let Some((_, path)) = shim.fs.resolve_hfs_path(in_vref, in_dir_id, &name) else {
                cpu.r[3] = pb_set_result(mem, pb, FNF_ERR);
                return Some(Ok(()));
            };
            match shim.fs.open_file(&path, perm) {
                Ok(refnum) => {
                    mem.write_u16(pb.wrapping_add(24), refnum as u16);
                    eprintln!("  [FS] {symbol}({name:?}) -> refNum={refnum} ({})", path.display());
                    cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
                }
                Err(err) => {
                    eprintln!("  [FS] {symbol}({name:?}) -> err={err} ({})", path.display());
                    cpu.r[3] = pb_set_result(mem, pb, err);
                }
            }
            Ok(())
        }
        "FSpOpenDF" => {
            // OSErr FSpOpenDF(const FSSpec *spec, SInt8 permission, short *refNum)
            let spec_ptr = cpu.r[3];
            let perm = cpu.r[4] as i8;
            let ref_out = cpu.r[5];
            let vref = mem.read_i16(spec_ptr);
            let par_id = mem.read_u32(spec_ptr.wrapping_add(2)) as i32;
            let name = mem.read_pstr(spec_ptr.wrapping_add(6));
            let Some((_, path)) = shim.fs.resolve_hfs_path(vref, par_id, &name) else {
                cpu.r[3] = FNF_ERR as i32 as u32;
                return Some(Ok(()));
            };
            match shim.fs.open_file(&path, perm) {
                Ok(refnum) => {
                    if ref_out != 0 {
                        mem.write_u16(ref_out, refnum as u16);
                    }
                    eprintln!("  [FS] FSpOpenDF({name:?}) -> refNum={refnum} ({})", path.display());
                    cpu.r[3] = NO_ERR as i32 as u32;
                }
                Err(err) => {
                    eprintln!("  [FS] FSpOpenDF({name:?}) -> err={err} ({})", path.display());
                    cpu.r[3] = err as i32 as u32;
                }
            }
            Ok(())
        }
        "PBHCreateSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let in_dir_id = mem.read_u32(pb.wrapping_add(48)) as i32;
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            if let Some((rv, path)) = shim.fs.resolve_hfs_path(in_vref, in_dir_id, &name) {
                if rv == VOL_CD {
                    cpu.r[3] = pb_set_result(mem, pb, WPR_ERR);
                } else if path.exists() {
                    cpu.r[3] = pb_set_result(mem, pb, DUP_FN_ERR);
                } else {
                    if let Some(p) = path.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let err = match File::create(&path) {
                        Ok(_) => NO_ERR,
                        Err(_) => IO_ERR,
                    };
                    eprintln!("  [FS] PBHCreateSync({name:?}) -> err={err} ({})", path.display());
                    cpu.r[3] = pb_set_result(mem, pb, err);
                }
            } else {
                cpu.r[3] = pb_set_result(mem, pb, DIR_NF_ERR);
            }
            Ok(())
        }
        "PBDirCreateSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let in_dir_id = mem.read_u32(pb.wrapping_add(48)) as i32;
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            if let Some((rv, path)) = shim.fs.resolve_hfs_path(in_vref, in_dir_id, &name) {
                if rv == VOL_CD || rv == VOL_HD {
                    cpu.r[3] = pb_set_result(mem, pb, WPR_ERR);
                } else if fs::create_dir_all(&path).is_ok() {
                    let id = shim.fs.intern_dir(rv, &path);
                    mem.write_u32(pb.wrapping_add(48), id as u32);
                    cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
                } else {
                    cpu.r[3] = pb_set_result(mem, pb, IO_ERR);
                }
            } else {
                cpu.r[3] = pb_set_result(mem, pb, DIR_NF_ERR);
            }
            Ok(())
        }
        "PBHDeleteSync" => {
            let pb = cpu.r[3];
            let name_ptr = mem.read_u32(pb.wrapping_add(18));
            let in_vref = mem.read_i16(pb.wrapping_add(22));
            let in_dir_id = mem.read_u32(pb.wrapping_add(48)) as i32;
            let name = if name_ptr != 0 { mem.read_pstr(name_ptr) } else { String::new() };
            if let Some((rv, path)) = shim.fs.resolve_hfs_path(in_vref, in_dir_id, &name) {
                if rv == VOL_CD {
                    cpu.r[3] = pb_set_result(mem, pb, WPR_ERR);
                } else if path.is_file() {
                    let err = if fs::remove_file(&path).is_ok() { NO_ERR } else { IO_ERR };
                    cpu.r[3] = pb_set_result(mem, pb, err);
                } else if path.is_dir() {
                    let err = if fs::remove_dir(&path).is_ok() { NO_ERR } else { IO_ERR };
                    cpu.r[3] = pb_set_result(mem, pb, err);
                } else {
                    cpu.r[3] = pb_set_result(mem, pb, FNF_ERR);
                }
            } else {
                cpu.r[3] = pb_set_result(mem, pb, FNF_ERR);
            }
            Ok(())
        }
        "PBReadSync" | "PBReadAsync" => {
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            let buf_ptr = mem.read_u32(pb.wrapping_add(32));
            let req_count = mem.read_u32(pb.wrapping_add(36)) as usize;
            let pos_mode = mem.read_i16(pb.wrapping_add(44)) & 0x03;
            let pos_off = mem.read_u32(pb.wrapping_add(46)) as i32 as i64;

            let Some(of) = shim.fs.open_files.get_mut(&refnum) else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
                return Some(Ok(()));
            };
            let seek_res = match pos_mode {
                0 => of.file.stream_position(),
                1 => of.file.seek(SeekFrom::Start(pos_off.max(0) as u64)),
                2 => of.file.seek(SeekFrom::End(pos_off)),
                3 => of.file.seek(SeekFrom::Current(pos_off)),
                _ => of.file.stream_position(),
            };
            if seek_res.is_err() {
                cpu.r[3] = pb_set_result(mem, pb, POS_ERR);
                return Some(Ok(()));
            }
            let mut tmp = vec![0u8; req_count];
            let mut total = 0usize;
            while total < req_count {
                match of.file.read(&mut tmp[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(_) => {
                        cpu.r[3] = pb_set_result(mem, pb, IO_ERR);
                        return Some(Ok(()));
                    }
                }
            }
            if total > 0 {
                if let Err(e) = mem.write_slice(buf_ptr, &tmp[..total]) {
                    return Some(Err(e.into()));
                }
            }
            let cur_pos = of.file.stream_position().unwrap_or(0) as u32;
            mem.write_u32(pb.wrapping_add(40), total as u32);
            mem.write_u32(pb.wrapping_add(46), cur_pos);
            let err = if total < req_count { EOF_ERR } else { NO_ERR };
            cpu.r[3] = pb_set_result(mem, pb, err);
            Ok(())
        }
        "PBWriteSync" | "PBWriteAsync" => {
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            let buf_ptr = mem.read_u32(pb.wrapping_add(32));
            let req_count = mem.read_u32(pb.wrapping_add(36)) as usize;
            let pos_mode = mem.read_i16(pb.wrapping_add(44)) & 0x03;
            let pos_off = mem.read_u32(pb.wrapping_add(46)) as i32 as i64;

            let Some(of) = shim.fs.open_files.get_mut(&refnum) else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
                return Some(Ok(()));
            };
            if !of.writable {
                cpu.r[3] = pb_set_result(mem, pb, WPR_ERR);
                return Some(Ok(()));
            }
            let _ = match pos_mode {
                1 => of.file.seek(SeekFrom::Start(pos_off.max(0) as u64)),
                2 => of.file.seek(SeekFrom::End(pos_off)),
                3 => of.file.seek(SeekFrom::Current(pos_off)),
                _ => of.file.stream_position(),
            };
            let bytes = match mem.read_slice(buf_ptr, req_count) {
                Ok(s) => s.to_vec(),
                Err(e) => return Some(Err(e.into())),
            };
            match of.file.write_all(&bytes) {
                Ok(()) => {
                    let cur_pos = of.file.stream_position().unwrap_or(0) as u32;
                    mem.write_u32(pb.wrapping_add(40), req_count as u32);
                    mem.write_u32(pb.wrapping_add(46), cur_pos);
                    cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
                }
                Err(_) => {
                    cpu.r[3] = pb_set_result(mem, pb, IO_ERR);
                }
            }
            Ok(())
        }
        "PBGetEOFSync" | "PBGetEOFAsync" => {
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            if let Some(of) = shim.fs.open_files.get(&refnum) {
                let len = of.file.metadata().map(|m| m.len() as u32).unwrap_or(0);
                mem.write_u32(pb.wrapping_add(28), len); // ioMisc = EOF
                cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
            } else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
            }
            Ok(())
        }
        "PBSetEOFSync" | "PBSetEOFAsync" => {
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            let new_eof = mem.read_u32(pb.wrapping_add(28)) as u64;
            if let Some(of) = shim.fs.open_files.get_mut(&refnum) {
                let err = if of.file.set_len(new_eof).is_ok() { NO_ERR } else { IO_ERR };
                cpu.r[3] = pb_set_result(mem, pb, err);
            } else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
            }
            Ok(())
        }
        "PBSetFPosSync" | "PBSetFPosAsync" => {
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            let pos_mode = mem.read_i16(pb.wrapping_add(44)) & 0x03;
            let pos_off = mem.read_u32(pb.wrapping_add(46)) as i32 as i64;
            if let Some(of) = shim.fs.open_files.get_mut(&refnum) {
                let r = match pos_mode {
                    0 => of.file.stream_position(),
                    1 => of.file.seek(SeekFrom::Start(pos_off.max(0) as u64)),
                    2 => of.file.seek(SeekFrom::End(pos_off)),
                    3 => of.file.seek(SeekFrom::Current(pos_off)),
                    _ => of.file.stream_position(),
                };
                match r {
                    Ok(p) => {
                        mem.write_u32(pb.wrapping_add(46), p as u32);
                        cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
                    }
                    Err(_) => {
                        cpu.r[3] = pb_set_result(mem, pb, POS_ERR);
                    }
                }
            } else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
            }
            Ok(())
        }
        "SetFPos" => {
            // OSErr SetFPos(short refNum, short posMode, long posOff)
            let refnum = cpu.r[3] as i16;
            let pos_mode = (cpu.r[4] as i16) & 0x03;
            let pos_off = cpu.r[5] as i32 as i64;
            if let Some(of) = shim.fs.open_files.get_mut(&refnum) {
                let r = match pos_mode {
                    0 => of.file.stream_position(),
                    1 => of.file.seek(SeekFrom::Start(pos_off.max(0) as u64)),
                    2 => of.file.seek(SeekFrom::End(pos_off)),
                    3 => of.file.seek(SeekFrom::Current(pos_off)),
                    _ => of.file.stream_position(),
                };
                cpu.r[3] = if r.is_ok() { NO_ERR } else { POS_ERR } as i32 as u32;
            } else {
                cpu.r[3] = RF_NUM_ERR as i32 as u32;
            }
            Ok(())
        }
        "PBCloseSync" => {
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            let err = if shim.fs.open_files.remove(&refnum).is_some() {
                NO_ERR
            } else {
                RF_NUM_ERR
            };
            cpu.r[3] = pb_set_result(mem, pb, err);
            Ok(())
        }
        "FSClose" | "FSCloseFork" => {
            let refnum = cpu.r[3] as i16;
            let err = if shim.fs.open_files.remove(&refnum).is_some() {
                NO_ERR
            } else {
                RF_NUM_ERR
            };
            cpu.r[3] = err as i32 as u32;
            Ok(())
        }
        "FSOpenFork" => {
            // OSErr FSOpenFork(const FSRef *ref, UniCharCount forkNameLength, const UniChar *forkName, SInt8 permissions, SInt16 *forkRefNum)
            let fsref_ptr = cpu.r[3];
            let perm = cpu.r[6] as i8;
            let ref_out = cpu.r[7];
            let Some(id) = read_fsref_id(mem, fsref_ptr) else {
                cpu.r[3] = PARAM_ERR as i32 as u32;
                return Some(Ok(()));
            };
            let Some(node) = shim.fs.get_fsref(id).cloned() else {
                cpu.r[3] = FNF_ERR as i32 as u32;
                return Some(Ok(()));
            };
            match shim.fs.open_file(&node.host_path, perm) {
                Ok(refnum) => {
                    if ref_out != 0 {
                        mem.write_u16(ref_out, refnum as u16);
                    }
                    cpu.r[3] = NO_ERR as i32 as u32;
                }
                Err(err) => {
                    cpu.r[3] = err as i32 as u32;
                }
            }
            Ok(())
        }
        "PBReadForkSync" | "PBReadForkAsync" => {
            // FSForkIOParam: ioResult(+16), forkRefNum(+24), positionMode(+28 u16), positionOffset(+32 i64), requestCount(+40 u32), actualCount(+44 u32), buffer(+48 u32)
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            let pos_mode = mem.read_u16(pb.wrapping_add(28)) & 0x03;
            let pos_off = mem.read_u64(pb.wrapping_add(32)) as i64;
            let req_count = mem.read_u32(pb.wrapping_add(40)) as usize;
            let buf_ptr = mem.read_u32(pb.wrapping_add(48));
            let Some(of) = shim.fs.open_files.get_mut(&refnum) else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
                return Some(Ok(()));
            };
            let _ = match pos_mode {
                1 => of.file.seek(SeekFrom::Start(pos_off.max(0) as u64)),
                2 => of.file.seek(SeekFrom::End(pos_off)),
                3 => of.file.seek(SeekFrom::Current(pos_off)),
                _ => of.file.stream_position(),
            };
            let mut tmp = vec![0u8; req_count];
            let mut total = 0usize;
            while total < req_count {
                match of.file.read(&mut tmp[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(_) => {
                        cpu.r[3] = pb_set_result(mem, pb, IO_ERR);
                        return Some(Ok(()));
                    }
                }
            }
            if total > 0 {
                if let Err(e) = mem.write_slice(buf_ptr, &tmp[..total]) {
                    return Some(Err(e.into()));
                }
            }
            mem.write_u32(pb.wrapping_add(44), total as u32);
            let err = if total < req_count { EOF_ERR } else { NO_ERR };
            cpu.r[3] = pb_set_result(mem, pb, err);
            Ok(())
        }
        "PBGetForkSizeSync" | "PBGetForkSizeAsync" => {
            // FSForkIOParam: forkRefNum(+24), positionOffset(+32 u64 receives fork size)
            let pb = cpu.r[3];
            let refnum = mem.read_i16(pb.wrapping_add(24));
            if let Some(of) = shim.fs.open_files.get(&refnum) {
                let len = of.file.metadata().map(|m| m.len()).unwrap_or(0);
                mem.write_u64(pb.wrapping_add(32), len);
                cpu.r[3] = pb_set_result(mem, pb, NO_ERR);
            } else {
                cpu.r[3] = pb_set_result(mem, pb, RF_NUM_ERR);
            }
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}

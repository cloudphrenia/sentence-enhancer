use std::collections::{BTreeMap, HashMap};
use std::fmt;

use pef::{LoadedPefImage, IMPORT_TVECT_BASE};

pub const STACK_BASE: u32 = 0x0E00_0000;
pub const STACK_SIZE: usize = 1024 * 1024; // 1 MiB
pub const INITIAL_SP: u32 = STACK_BASE + (STACK_SIZE as u32) - 0x100;

pub const HEAP_BASE: u32 = 0x1000_0000;
pub const HEAP_SIZE: usize = 128 * 1024 * 1024; // 128 MiB

/// Master pointer table for Classic Mac OS Handles (`Handle = Ptr*`).
pub const MASTER_PTR_BASE: u32 = 0x0F80_0000;
pub const MASTER_PTR_SIZE: usize = 512 * 1024; // 131,072 simultaneous live handles (recycled on free!)

#[derive(Debug)]
pub enum MemoryError {
    OutOfBounds { addr: u32, size: usize, write: bool },
    OutOfMemory { requested: usize },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemoryError::OutOfBounds { addr, size, write } => {
                let kind = if *write { "write" } else { "read" };
                write!(f, "guest memory {kind} out of bounds: addr=0x{addr:08x} size={size}")
            }
            MemoryError::OutOfMemory { requested } => {
                write!(f, "guest heap out of memory (requested {requested} bytes)")
            }
        }
    }
}

impl std::error::Error for MemoryError {}

#[cold]
#[inline(never)]
fn panic_oob(addr: u32, size: usize, write: bool) -> ! {
    panic!(
        "{}",
        MemoryError::OutOfBounds { addr, size, write }
    );
}

/// Big-endian 32-bit guest address space hosting PEF Code, Data, Stack,
/// Synthetic Import TVectors, Mac Handle Master Pointers, and Heap.
///
/// Uses direct O(1) region dispatch (Heap -> Stack -> Data -> Cold regions)
/// so lifted PowerPC loads/stores execute in a few instructions without looping.
pub struct GuestMemory {
    heap: Vec<u8>,
    stack: Vec<u8>,
    data_base: u32,
    data: Vec<u8>,
    code_base: u32,
    code: Vec<u8>,
    master_ptrs: Vec<u8>,
    import_tvects: Vec<u8>,
    heap_cursor: usize,
    /// Active allocations: `addr -> (requested_size, aligned_capacity)`.
    alloc_sizes: HashMap<u32, (usize, usize)>,
    /// Coalesced free heap blocks keyed by guest address `addr -> size`.
    free_blocks: BTreeMap<u32, usize>,
    next_master_slot: usize,
    /// Recycled Handle addresses from `free_handle`.
    free_master_slots: Vec<u32>,
    handle_allocs: HashMap<u32, u32>, // handle_addr -> ptr_addr
}

impl GuestMemory {
    pub fn from_pef(image: &LoadedPefImage) -> Self {
        Self {
            heap: vec![0u8; HEAP_SIZE],
            stack: vec![0u8; STACK_SIZE],
            data_base: image.data_base,
            data: image.data.clone(),
            code_base: image.code_base,
            code: image.code.clone(),
            master_ptrs: vec![0u8; MASTER_PTR_SIZE],
            import_tvects: image.import_tvects.clone(),
            heap_cursor: 16, // keep offset 0 unused
            alloc_sizes: HashMap::new(),
            free_blocks: BTreeMap::new(),
            next_master_slot: 1,
            free_master_slots: Vec::new(),
            handle_allocs: HashMap::new(),
        }
    }

    /// Empty standalone memory (useful for CPU/lifter unit tests).
    pub fn new_test() -> Self {
        Self {
            heap: vec![0u8; 4 * 1024 * 1024],
            stack: vec![0u8; STACK_SIZE],
            data_base: 0x0040_0000,
            data: Vec::new(),
            code_base: 0x0010_0000,
            code: Vec::new(),
            master_ptrs: vec![0u8; MASTER_PTR_SIZE],
            import_tvects: Vec::new(),
            heap_cursor: 16,
            alloc_sizes: HashMap::new(),
            free_blocks: BTreeMap::new(),
            next_master_slot: 1,
            free_master_slots: Vec::new(),
            handle_allocs: HashMap::new(),
        }
    }

    #[inline(always)]
    pub fn read_slice(&self, addr: u32, len: usize) -> Result<&[u8], MemoryError> {
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if let Some(s) = self.heap.get(off..off.wrapping_add(len)) {
                return Ok(s);
            }
        } else if addr >= STACK_BASE {
            if addr < MASTER_PTR_BASE {
                if addr < IMPORT_TVECT_BASE {
                    let off = (addr - STACK_BASE) as usize;
                    if let Some(s) = self.stack.get(off..off.wrapping_add(len)) {
                        return Ok(s);
                    }
                } else {
                    let off = (addr - IMPORT_TVECT_BASE) as usize;
                    if let Some(s) = self.import_tvects.get(off..off.wrapping_add(len)) {
                        return Ok(s);
                    }
                }
            } else {
                let off = (addr - MASTER_PTR_BASE) as usize;
                if let Some(s) = self.master_ptrs.get(off..off.wrapping_add(len)) {
                    return Ok(s);
                }
            }
        } else if addr >= self.data_base {
            let off = (addr - self.data_base) as usize;
            if let Some(s) = self.data.get(off..off.wrapping_add(len)) {
                return Ok(s);
            }
        } else if addr >= self.code_base {
            let off = (addr - self.code_base) as usize;
            if let Some(s) = self.code.get(off..off.wrapping_add(len)) {
                return Ok(s);
            }
        }
        Err(MemoryError::OutOfBounds {
            addr,
            size: len,
            write: false,
        })
    }

    #[inline(always)]
    pub fn write_slice(&mut self, addr: u32, src: &[u8]) -> Result<(), MemoryError> {
        let len = src.len();
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if let Some(dst) = self.heap.get_mut(off..off.wrapping_add(len)) {
                dst.copy_from_slice(src);
                return Ok(());
            }
        } else if addr >= STACK_BASE {
            if addr < MASTER_PTR_BASE {
                let off = (addr - STACK_BASE) as usize;
                if let Some(dst) = self.stack.get_mut(off..off.wrapping_add(len)) {
                    dst.copy_from_slice(src);
                    return Ok(());
                }
            } else {
                let off = (addr - MASTER_PTR_BASE) as usize;
                if let Some(dst) = self.master_ptrs.get_mut(off..off.wrapping_add(len)) {
                    dst.copy_from_slice(src);
                    return Ok(());
                }
            }
        } else if addr >= self.data_base {
            let off = (addr - self.data_base) as usize;
            if let Some(dst) = self.data.get_mut(off..off.wrapping_add(len)) {
                dst.copy_from_slice(src);
                return Ok(());
            }
        }
        Err(MemoryError::OutOfBounds {
            addr,
            size: len,
            write: true,
        })
    }

    #[inline(always)]
    pub fn read_u8(&self, addr: u32) -> u8 {
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if off < self.heap.len() {
                return self.heap[off];
            }
        } else if addr >= STACK_BASE && addr < IMPORT_TVECT_BASE {
            let off = (addr - STACK_BASE) as usize;
            if off < self.stack.len() {
                return self.stack[off];
            }
        } else if addr >= self.data_base && addr < STACK_BASE {
            let off = (addr - self.data_base) as usize;
            if off < self.data.len() {
                return self.data[off];
            }
        }
        match self.read_slice(addr, 1) {
            Ok(s) => s[0],
            Err(_) => panic_oob(addr, 1, false),
        }
    }

    #[inline(always)]
    pub fn read_u16(&self, addr: u32) -> u16 {
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if off + 2 <= self.heap.len() {
                return u16::from_be_bytes([self.heap[off], self.heap[off + 1]]);
            }
        } else if addr >= STACK_BASE && addr < IMPORT_TVECT_BASE {
            let off = (addr - STACK_BASE) as usize;
            if off + 2 <= self.stack.len() {
                return u16::from_be_bytes([self.stack[off], self.stack[off + 1]]);
            }
        } else if addr >= self.data_base && addr < STACK_BASE {
            let off = (addr - self.data_base) as usize;
            if off + 2 <= self.data.len() {
                return u16::from_be_bytes([self.data[off], self.data[off + 1]]);
            }
        }
        match self.read_slice(addr, 2) {
            Ok(s) => u16::from_be_bytes([s[0], s[1]]),
            Err(_) => panic_oob(addr, 2, false),
        }
    }

    #[inline(always)]
    pub fn read_i16(&self, addr: u32) -> i16 {
        self.read_u16(addr) as i16
    }

    #[inline(always)]
    pub fn read_u32(&self, addr: u32) -> u32 {
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if off + 4 <= self.heap.len() {
                return u32::from_be_bytes([
                    self.heap[off],
                    self.heap[off + 1],
                    self.heap[off + 2],
                    self.heap[off + 3],
                ]);
            }
        } else if addr >= STACK_BASE && addr < IMPORT_TVECT_BASE {
            let off = (addr - STACK_BASE) as usize;
            if off + 4 <= self.stack.len() {
                return u32::from_be_bytes([
                    self.stack[off],
                    self.stack[off + 1],
                    self.stack[off + 2],
                    self.stack[off + 3],
                ]);
            }
        } else if addr >= self.data_base && addr < STACK_BASE {
            let off = (addr - self.data_base) as usize;
            if off + 4 <= self.data.len() {
                return u32::from_be_bytes([
                    self.data[off],
                    self.data[off + 1],
                    self.data[off + 2],
                    self.data[off + 3],
                ]);
            }
        }
        match self.read_slice(addr, 4) {
            Ok(s) => u32::from_be_bytes([s[0], s[1], s[2], s[3]]),
            Err(_) => panic_oob(addr, 4, false),
        }
    }

    #[inline(always)]
    pub fn read_u64(&self, addr: u32) -> u64 {
        match self.read_slice(addr, 8) {
            Ok(s) => u64::from_be_bytes(s.try_into().unwrap()),
            Err(_) => panic_oob(addr, 8, false),
        }
    }

    #[inline(always)]
    pub fn read_f32(&self, addr: u32) -> f32 {
        f32::from_bits(self.read_u32(addr))
    }

    #[inline(always)]
    pub fn read_f64(&self, addr: u32) -> f64 {
        f64::from_bits(self.read_u64(addr))
    }

    #[inline(always)]
    pub fn write_u8(&mut self, addr: u32, v: u8) {
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if off < self.heap.len() {
                self.heap[off] = v;
                return;
            }
        } else if addr >= STACK_BASE && addr < IMPORT_TVECT_BASE {
            let off = (addr - STACK_BASE) as usize;
            if off < self.stack.len() {
                self.stack[off] = v;
                return;
            }
        } else if addr >= self.data_base && addr < STACK_BASE {
            let off = (addr - self.data_base) as usize;
            if off < self.data.len() {
                self.data[off] = v;
                return;
            }
        }
        if self.write_slice(addr, &[v]).is_err() {
            panic_oob(addr, 1, true);
        }
    }

    #[inline(always)]
    pub fn write_u16(&mut self, addr: u32, v: u16) {
        let b = v.to_be_bytes();
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if off + 2 <= self.heap.len() {
                self.heap[off] = b[0];
                self.heap[off + 1] = b[1];
                return;
            }
        } else if addr >= STACK_BASE && addr < IMPORT_TVECT_BASE {
            let off = (addr - STACK_BASE) as usize;
            if off + 2 <= self.stack.len() {
                self.stack[off] = b[0];
                self.stack[off + 1] = b[1];
                return;
            }
        } else if addr >= self.data_base && addr < STACK_BASE {
            let off = (addr - self.data_base) as usize;
            if off + 2 <= self.data.len() {
                self.data[off] = b[0];
                self.data[off + 1] = b[1];
                return;
            }
        }
        if self.write_slice(addr, &b).is_err() {
            panic_oob(addr, 2, true);
        }
    }

    #[inline(always)]
    pub fn write_u32(&mut self, addr: u32, v: u32) {
        let b = v.to_be_bytes();
        if addr >= HEAP_BASE {
            let off = (addr - HEAP_BASE) as usize;
            if off + 4 <= self.heap.len() {
                self.heap[off..off + 4].copy_from_slice(&b);
                return;
            }
        } else if addr >= STACK_BASE && addr < IMPORT_TVECT_BASE {
            let off = (addr - STACK_BASE) as usize;
            if off + 4 <= self.stack.len() {
                self.stack[off..off + 4].copy_from_slice(&b);
                return;
            }
        } else if addr >= self.data_base && addr < STACK_BASE {
            let off = (addr - self.data_base) as usize;
            if off + 4 <= self.data.len() {
                self.data[off..off + 4].copy_from_slice(&b);
                return;
            }
        }
        if self.write_slice(addr, &b).is_err() {
            panic_oob(addr, 4, true);
        }
    }

    #[inline(always)]
    pub fn write_u64(&mut self, addr: u32, v: u64) {
        if self.write_slice(addr, &v.to_be_bytes()).is_err() {
            panic_oob(addr, 8, true);
        }
    }

    #[inline(always)]
    pub fn write_f32(&mut self, addr: u32, v: f32) {
        self.write_u32(addr, v.to_bits());
    }

    #[inline(always)]
    pub fn write_f64(&mut self, addr: u32, v: f64) {
        self.write_u64(addr, v.to_bits());
    }

    /// Allocate a 16-byte aligned block from guest heap (`NewPtr` / `NewPtrClear`),
    /// reusing freed blocks from the coalesced free-list before bumping `heap_cursor`.
    pub fn alloc_ptr(&mut self, size: usize, zero: bool) -> Result<u32, MemoryError> {
        let alloc_len = (size.max(1) + 15) & !15;

        // First-fit lookup in coalesced free-list
        let found = self
            .free_blocks
            .iter()
            .find(|&(_, &blk_sz)| blk_sz >= alloc_len)
            .map(|(&addr, &blk_sz)| (addr, blk_sz));

        let addr = if let Some((blk_addr, blk_sz)) = found {
            self.free_blocks.remove(&blk_addr);
            if blk_sz > alloc_len {
                let rem_addr = blk_addr + (alloc_len as u32);
                self.free_blocks.insert(rem_addr, blk_sz - alloc_len);
            }
            if zero {
                let off = (blk_addr - HEAP_BASE) as usize;
                self.heap[off..off + alloc_len].fill(0);
            }
            blk_addr
        } else {
            let aligned_cursor = (self.heap_cursor + 15) & !15;
            if aligned_cursor + alloc_len > self.heap.len() {
                return Err(MemoryError::OutOfMemory { requested: size });
            }
            if zero {
                self.heap[aligned_cursor..aligned_cursor + alloc_len].fill(0);
            }
            let a = HEAP_BASE + aligned_cursor as u32;
            self.heap_cursor = aligned_cursor + alloc_len;
            a
        };

        self.alloc_sizes.insert(addr, (size, alloc_len));
        Ok(addr)
    }

    pub fn free_ptr(&mut self, addr: u32) {
        let Some((_, mut cap)) = self.alloc_sizes.remove(&addr) else {
            return;
        };
        let mut start = addr;

        // Coalesce with preceding free block if immediately adjacent
        if let Some((&prev_addr, &prev_len)) = self.free_blocks.range(..start).next_back() {
            if prev_addr.wrapping_add(prev_len as u32) == start {
                self.free_blocks.remove(&prev_addr);
                start = prev_addr;
                cap += prev_len;
            }
        }
        // Coalesce with following free block if immediately adjacent
        let end_addr = start.wrapping_add(cap as u32);
        if let Some(next_len) = self.free_blocks.remove(&end_addr) {
            cap += next_len;
        }
        self.free_blocks.insert(start, cap);
    }

    pub fn ptr_size(&self, addr: u32) -> Option<usize> {
        self.alloc_sizes.get(&addr).map(|&(req, _)| req)
    }

    /// Allocate a Classic Mac OS `Handle` (pointer to master pointer holding `Ptr`),
    /// recycling master pointer slots freed by `free_handle`.
    pub fn alloc_handle(&mut self, size: usize, zero: bool) -> Result<u32, MemoryError> {
        let ptr = self.alloc_ptr(size, zero)?;
        let handle = if let Some(recycled) = self.free_master_slots.pop() {
            recycled
        } else {
            let slot_off = self.next_master_slot * 4;
            if slot_off + 4 > MASTER_PTR_SIZE {
                self.free_ptr(ptr);
                return Err(MemoryError::OutOfMemory { requested: 4 });
            }
            self.next_master_slot += 1;
            MASTER_PTR_BASE + slot_off as u32
        };
        self.write_u32(handle, ptr);
        self.handle_allocs.insert(handle, ptr);
        Ok(handle)
    }

    pub fn free_handle(&mut self, handle: u32) {
        if let Some(ptr) = self.handle_allocs.remove(&handle) {
            self.free_ptr(ptr);
            let _ = self.write_slice(handle, &0u32.to_be_bytes());
            self.free_master_slots.push(handle);
        }
    }

    pub fn handle_size(&self, handle: u32) -> Option<usize> {
        let ptr = self.handle_allocs.get(&handle).copied()?;
        self.ptr_size(ptr)
    }

    pub fn update_handle_ptr(&mut self, handle: u32, new_ptr: u32) {
        if let Some(old_ptr) = self.handle_allocs.get(&handle).copied() {
            if old_ptr != new_ptr {
                self.free_ptr(old_ptr);
            }
        }
        self.write_u32(handle, new_ptr);
        self.handle_allocs.insert(handle, new_ptr);
    }

    pub fn read_cstr(&self, addr: u32, max_len: usize) -> String {
        let mut bytes = Vec::new();
        for i in 0..max_len {
            let Ok(b) = self.read_slice(addr.wrapping_add(i as u32), 1) else {
                break;
            };
            if b[0] == 0 {
                break;
            }
            bytes.push(b[0]);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn read_pstr(&self, addr: u32) -> String {
        let Ok(len_b) = self.read_slice(addr, 1) else {
            return String::new();
        };
        let len = len_b[0] as usize;
        match self.read_slice(addr.wrapping_add(1), len) {
            Ok(s) => String::from_utf8_lossy(s).into_owned(),
            Err(_) => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_handle_and_heap_recycling() {
        let mut mem = GuestMemory::new_test();
        // Simulate 100,000 per-frame NewRgn/DisposeRgn calls (> 65,536!)
        for _ in 0..100_000 {
            let h = mem.alloc_handle(10, true).expect("alloc_handle should recycle");
            mem.free_handle(h);
        }
        assert!(mem.next_master_slot <= 4);
        assert!(mem.heap_cursor <= 64);
    }
}

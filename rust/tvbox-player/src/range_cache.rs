//! Rust-owned virtual memory slab allocator for playback sample blocks and
//! rolling 24 MiB HTTP Range windows.
//!
//! - Sample blocks: 64 KiB blocks backed by one 96 MiB virtual reservation;
//!   pages are committed on demand, released with `MADV_DONTNEED` on free,
//!   and the entire reservation is unmapped at zero live owners.
//! - Rolling Range slabs: reuses up to two 24 MiB slabs during active playback
//!   to eliminate repeated `mmap`/`munmap` TLB shootdowns and page faults;
//!   unmaps every pooled slab immediately when active Range owners hit zero.

use std::ffi::c_void;
use std::sync::Mutex;

pub const SAMPLE_BLOCK_BYTES: usize = 64 * 1024;
pub const SAMPLE_SLOTS: usize = (96 * 1024 * 1024) / SAMPLE_BLOCK_BYTES;
pub const RANGE_SLAB_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_POOLED_RANGE_SLABS: usize = 2;

trait PageBackend {
    unsafe fn alloc_pages(&self, len: usize) -> *mut u8;
    unsafe fn free_pages(&self, ptr: *mut u8, len: usize) -> bool;
    unsafe fn discard_pages(&self, ptr: *mut u8, len: usize);
}

#[cfg(unix)]
struct UnixPageBackend;

#[cfg(unix)]
mod unix_sys {
    use std::ffi::{c_int, c_void};

    pub const PROT_READ: c_int = 0x1;
    pub const PROT_WRITE: c_int = 0x2;
    pub const MAP_PRIVATE: c_int = 0x02;
    pub const MAP_ANONYMOUS: c_int = 0x20;
    pub const MADV_DONTNEED: c_int = 4;

    extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: isize,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, length: usize) -> c_int;
        pub fn madvise(addr: *mut c_void, length: usize, advice: c_int) -> c_int;
    }
}

#[cfg(unix)]
impl PageBackend for UnixPageBackend {
    unsafe fn alloc_pages(&self, len: usize) -> *mut u8 {
        let ptr = unsafe {
            unix_sys::mmap(
                std::ptr::null_mut(),
                len,
                unix_sys::PROT_READ | unix_sys::PROT_WRITE,
                unix_sys::MAP_PRIVATE | unix_sys::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == (!0usize as *mut c_void) {
            std::ptr::null_mut()
        } else {
            ptr.cast()
        }
    }

    unsafe fn free_pages(&self, ptr: *mut u8, len: usize) -> bool {
        unsafe { unix_sys::munmap(ptr.cast(), len) == 0 }
    }

    unsafe fn discard_pages(&self, ptr: *mut u8, len: usize) {
        unsafe {
            let _ = unix_sys::madvise(ptr.cast(), len, unix_sys::MADV_DONTNEED);
        }
    }
}

#[cfg(not(unix))]
struct FallbackPageBackend;

#[cfg(not(unix))]
impl PageBackend for FallbackPageBackend {
    unsafe fn alloc_pages(&self, len: usize) -> *mut u8 {
        let layout = match std::alloc::Layout::from_size_align(len, 4096) {
            Ok(l) => l,
            Err(_) => return std::ptr::null_mut(),
        };
        unsafe { std::alloc::alloc_zeroed(layout) }
    }

    unsafe fn free_pages(&self, ptr: *mut u8, len: usize) -> bool {
        if let Ok(layout) = std::alloc::Layout::from_size_align(len, 4096) {
            unsafe {
                std::alloc::dealloc(ptr, layout);
            }
            true
        } else {
            false
        }
    }

    unsafe fn discard_pages(&self, _ptr: *mut u8, _len: usize) {}
}

struct SamplePool {
    mapping: usize,
    free_slots: Vec<u16>,
    live_slots: Vec<bool>,
}

impl SamplePool {
    const fn new() -> Self {
        Self {
            mapping: 0,
            free_slots: Vec::new(),
            live_slots: Vec::new(),
        }
    }

    fn slot_of(&self, addr: usize) -> Option<usize> {
        if self.mapping == 0 || addr < self.mapping {
            return None;
        }
        let offset = addr - self.mapping;
        if offset >= SAMPLE_BLOCK_BYTES * SAMPLE_SLOTS || offset % SAMPLE_BLOCK_BYTES != 0 {
            return None;
        }
        Some(offset / SAMPLE_BLOCK_BYTES)
    }

    unsafe fn allocate<B: PageBackend>(&mut self, backend: &B) -> *mut u8 {
        if self.mapping == 0 {
            let ptr = unsafe { backend.alloc_pages(SAMPLE_BLOCK_BYTES * SAMPLE_SLOTS) };
            if ptr.is_null() {
                return std::ptr::null_mut();
            }
            self.mapping = ptr as usize;
            self.free_slots = (0..SAMPLE_SLOTS as u16).collect();
            self.live_slots = vec![false; SAMPLE_SLOTS];
        }
        let Some(slot) = self.free_slots.pop() else {
            return std::ptr::null_mut();
        };
        self.live_slots[slot as usize] = true;
        (self.mapping + (slot as usize) * SAMPLE_BLOCK_BYTES) as *mut u8
    }

    unsafe fn release<B: PageBackend>(&mut self, backend: &B, ptr: *mut u8) -> bool {
        let addr = ptr as usize;
        let Some(slot) = self.slot_of(addr) else {
            return false;
        };
        if !self.live_slots[slot] {
            return true;
        }
        self.live_slots[slot] = false;
        self.free_slots.push(slot as u16);
        unsafe {
            backend.discard_pages(ptr, SAMPLE_BLOCK_BYTES);
        }
        if self.free_slots.len() == SAMPLE_SLOTS {
            let base = self.mapping as *mut u8;
            unsafe {
                let _ = backend.free_pages(base, SAMPLE_BLOCK_BYTES * SAMPLE_SLOTS);
            }
            self.mapping = 0;
            self.free_slots.clear();
            self.live_slots.clear();
        }
        true
    }
}

struct RangeSlabPool {
    pooled: [usize; MAX_POOLED_RANGE_SLABS],
    pooled_count: usize,
    active_count: usize,
}

impl RangeSlabPool {
    const fn new() -> Self {
        Self {
            pooled: [0; MAX_POOLED_RANGE_SLABS],
            pooled_count: 0,
            active_count: 0,
        }
    }

    unsafe fn allocate<B: PageBackend>(&mut self, backend: &B) -> *mut u8 {
        let ptr = if self.pooled_count > 0 {
            self.pooled_count -= 1;
            let p = self.pooled[self.pooled_count] as *mut u8;
            self.pooled[self.pooled_count] = 0;
            p
        } else {
            let p = unsafe { backend.alloc_pages(RANGE_SLAB_BYTES) };
            if p.is_null() {
                return std::ptr::null_mut();
            }
            p
        };
        self.active_count += 1;
        ptr
    }

    fn release_plan(
        &mut self,
        ptr: *mut u8,
        mapped_bytes: usize,
    ) -> ([usize; MAX_POOLED_RANGE_SLABS + 1], usize) {
        let mut to_unmap = [0usize; MAX_POOLED_RANGE_SLABS + 1];
        let mut unmap_count = 0usize;
        if mapped_bytes != RANGE_SLAB_BYTES {
            to_unmap[0] = ptr as usize;
            return (to_unmap, 1);
        }
        self.active_count = self.active_count.saturating_sub(1);
        if self.active_count == 0 {
            to_unmap[unmap_count] = ptr as usize;
            unmap_count += 1;
            while self.pooled_count > 0 {
                self.pooled_count -= 1;
                to_unmap[unmap_count] = self.pooled[self.pooled_count];
                self.pooled[self.pooled_count] = 0;
                unmap_count += 1;
            }
        } else if self.pooled_count < MAX_POOLED_RANGE_SLABS {
            self.pooled[self.pooled_count] = ptr as usize;
            self.pooled_count += 1;
        } else {
            to_unmap[unmap_count] = ptr as usize;
            unmap_count += 1;
        }
        (to_unmap, unmap_count)
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn note_trimmed(
        &mut self,
        original_bytes: usize,
        retained_bytes: usize,
    ) -> ([usize; MAX_POOLED_RANGE_SLABS], usize) {
        let mut to_unmap = [0usize; MAX_POOLED_RANGE_SLABS];
        let mut unmap_count = 0usize;
        if original_bytes != RANGE_SLAB_BYTES || retained_bytes == RANGE_SLAB_BYTES {
            return (to_unmap, 0);
        }
        self.active_count = self.active_count.saturating_sub(1);
        if self.active_count == 0 {
            while self.pooled_count > 0 {
                self.pooled_count -= 1;
                to_unmap[unmap_count] = self.pooled[self.pooled_count];
                self.pooled[self.pooled_count] = 0;
                unmap_count += 1;
            }
        }
        (to_unmap, unmap_count)
    }
}

static SAMPLE_POOL: Mutex<SamplePool> = Mutex::new(SamplePool::new());
static RANGE_POOL: Mutex<RangeSlabPool> = Mutex::new(RangeSlabPool::new());

#[cfg(unix)]
fn backend() -> UnixPageBackend {
    UnixPageBackend
}

#[cfg(not(unix))]
fn backend() -> FallbackPageBackend {
    FallbackPageBackend
}

/// # Safety
/// Returns a page-backed allocation of `capacity` bytes (or null on failure).
/// Must be released via `tvbox_range_release`.
#[no_mangle]
pub unsafe extern "C" fn tvbox_range_alloc(capacity: usize) -> *mut c_void {
    if capacity == 0 {
        return std::ptr::null_mut();
    }
    let b = backend();
    let ptr = if capacity == SAMPLE_BLOCK_BYTES {
        let mut pool = SAMPLE_POOL.lock().unwrap_or_else(|p| p.into_inner());
        unsafe { pool.allocate(&b) }
    } else if capacity == RANGE_SLAB_BYTES {
        let mut pool = RANGE_POOL.lock().unwrap_or_else(|p| p.into_inner());
        unsafe { pool.allocate(&b) }
    } else {
        std::ptr::null_mut()
    };
    let ptr = if ptr.is_null() {
        unsafe { b.alloc_pages(capacity) }
    } else {
        ptr
    };
    ptr.cast()
}

/// # Safety
/// `mapping` must be a live allocation of `capacity` bytes returned by `tvbox_range_alloc`.
/// Trims trailing unused pages on Unix and returns the retained byte count.
#[no_mangle]
pub unsafe extern "C" fn tvbox_range_trim(
    mapping: *mut c_void,
    capacity: usize,
    length: usize,
    page_size: usize,
) -> usize {
    if mapping.is_null() || length == 0 || length > capacity || page_size == 0 {
        return 0;
    }
    {
        let pool = SAMPLE_POOL.lock().unwrap_or_else(|p| p.into_inner());
        if pool.slot_of(mapping as usize).is_some() {
            return capacity;
        }
    }
    let Some(retained) = length
        .checked_add(page_size - 1)
        .map(|v| (v / page_size) * page_size)
    else {
        return capacity;
    };
    if retained >= capacity {
        return capacity;
    }
    #[cfg(unix)]
    {
        let b = backend();
        let unused = unsafe { mapping.cast::<u8>().add(retained) };
        if unsafe { b.free_pages(unused, capacity - retained) } {
            let (to_unmap, count) = {
                let mut pool = RANGE_POOL.lock().unwrap_or_else(|p| p.into_inner());
                pool.note_trimmed(capacity, retained)
            };
            for addr in &to_unmap[..count] {
                unsafe {
                    let _ = b.free_pages(*addr as *mut u8, RANGE_SLAB_BYTES);
                }
            }
            return retained;
        }
    }
    capacity
}

/// # Safety
/// `mapping` must be a live allocation of `mapped_bytes` returned by `tvbox_range_alloc`.
#[no_mangle]
pub unsafe extern "C" fn tvbox_range_release(mapping: *mut c_void, mapped_bytes: usize) {
    if mapping.is_null() || mapped_bytes == 0 {
        return;
    }
    let b = backend();
    let ptr = mapping.cast::<u8>();
    {
        let mut pool = SAMPLE_POOL.lock().unwrap_or_else(|p| p.into_inner());
        if unsafe { pool.release(&b, ptr) } {
            return;
        }
    }
    let (to_unmap, count) = {
        let mut pool = RANGE_POOL.lock().unwrap_or_else(|p| p.into_inner());
        pool.release_plan(ptr, mapped_bytes)
    };
    let free_len = if mapped_bytes == RANGE_SLAB_BYTES {
        RANGE_SLAB_BYTES
    } else {
        mapped_bytes
    };
    for addr in &to_unmap[..count] {
        unsafe {
            let _ = b.free_pages(*addr as *mut u8, free_len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockBackend {
        next_addr: AtomicUsize,
        allocs: AtomicUsize,
        frees: AtomicUsize,
        discards: AtomicUsize,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                next_addr: AtomicUsize::new(0x1000_0000),
                allocs: AtomicUsize::new(0),
                frees: AtomicUsize::new(0),
                discards: AtomicUsize::new(0),
            }
        }
    }

    impl PageBackend for MockBackend {
        unsafe fn alloc_pages(&self, len: usize) -> *mut u8 {
            self.allocs.fetch_add(1, Ordering::AcqRel);
            self.next_addr.fetch_add(len, Ordering::AcqRel) as *mut u8
        }

        unsafe fn free_pages(&self, _ptr: *mut u8, _len: usize) -> bool {
            self.frees.fetch_add(1, Ordering::AcqRel);
            true
        }

        unsafe fn discard_pages(&self, _ptr: *mut u8, _len: usize) {
            self.discards.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[test]
    fn range_slab_reuses_while_active_and_unmaps_all_at_zero_owners() {
        let backend = MockBackend::new();
        let mut pool = RangeSlabPool::new();

        let s1 = unsafe { pool.allocate(&backend) };
        let s2 = unsafe { pool.allocate(&backend) };
        assert_eq!(backend.allocs.load(Ordering::Acquire), 2);
        assert_eq!(pool.active_count, 2);

        // Release s1 while s2 is still active -> pooled, not unmapped.
        let (unmap, count) = pool.release_plan(s1, RANGE_SLAB_BYTES);
        assert_eq!(count, 0);
        assert_eq!(unmap[0], 0);
        assert_eq!(pool.pooled_count, 1);

        // Reallocate -> reuses s1 without calling mmap again.
        let s3 = unsafe { pool.allocate(&backend) };
        assert_eq!(s3, s1);
        assert_eq!(backend.allocs.load(Ordering::Acquire), 2);

        // Release s3 (pooled), then release s2 (active hits 0 -> unmaps both s2 and s3).
        let (_, c1) = pool.release_plan(s3, RANGE_SLAB_BYTES);
        assert_eq!(c1, 0);
        let (_, c2) = pool.release_plan(s2, RANGE_SLAB_BYTES);
        assert_eq!(c2, 2);
        assert_eq!(pool.active_count, 0);
        assert_eq!(pool.pooled_count, 0);
    }

    #[test]
    fn sample_pool_allocates_discards_and_unmaps_at_zero_live() {
        let backend = MockBackend::new();
        let mut pool = SamplePool::new();

        let a = unsafe { pool.allocate(&backend) };
        let b = unsafe { pool.allocate(&backend) };
        assert!(!a.is_null() && !b.is_null() && a != b);
        assert_eq!(backend.allocs.load(Ordering::Acquire), 1);

        assert!(unsafe { pool.release(&backend, a) });
        assert_eq!(backend.discards.load(Ordering::Acquire), 1);
        assert_eq!(backend.frees.load(Ordering::Acquire), 0);

        assert!(unsafe { pool.release(&backend, b) });
        assert_eq!(backend.discards.load(Ordering::Acquire), 2);
        assert_eq!(backend.frees.load(Ordering::Acquire), 1);
        assert_eq!(pool.mapping, 0);
    }
}

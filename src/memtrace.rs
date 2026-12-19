//! Heap accounting for memory investigations (`--features memtrace`).
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub struct Trace;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// Allocations of at least 256 KiB by power-of-two size class (2^18..2^29).
static BIG: [AtomicUsize; 12] = [const { AtomicUsize::new(0) }; 12];
static REALLOC_BIG: AtomicUsize = AtomicUsize::new(0);
static SEEN: AtomicUsize = AtomicUsize::new(0);
thread_local!(static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
/// Prints the nivora frames that asked for a large block (sampled).
fn where_from(kind: &str, size: usize) {
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    let bt = std::backtrace::Backtrace::force_capture().to_string();
    let frames: Vec<&str> = bt
        .lines()
        .filter(|l| l.contains("nivora::") && !l.contains("memtrace"))
        .map(|l| l.trim())
        .take(4)
        .collect();
    eprintln!(
        "memtrace site {kind} {}K <- {}",
        size >> 10,
        frames.join(" <- ")
    );
    BUSY.with(|b| b.set(false));
}
fn big(size: usize) {
    if size >= 1 << 18 {
        let c = (usize::BITS - 1 - size.leading_zeros()) as usize;
        BIG[(c - 18).min(11)].fetch_add(1, Relaxed);
    }
}
pub fn report() {
    let v: Vec<String> = BIG
        .iter()
        .enumerate()
        .map(|(i, a)| format!("{}K:{}", 256 << i, a.load(Relaxed)))
        .collect();
    eprintln!(
        "memtrace big_allocs {} big_reallocs={}",
        v.join(" "),
        REALLOC_BIG.load(Relaxed)
    );
}

unsafe impl GlobalAlloc for Trace {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        big(l.size());
        if l.size() >= 1 << 18 && SEEN.fetch_add(1, Relaxed).is_multiple_of(3000) {
            where_from("alloc", l.size());
        }
        if !p.is_null() {
            let n = NOW.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(n, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        NOW.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, size) };
        if size >= 1 << 18 {
            let n = REALLOC_BIG.fetch_add(1, Relaxed);
            if n.is_multiple_of(1500) {
                where_from("realloc", size);
            }
        }
        if !q.is_null() {
            if size > l.size() {
                let n = NOW.fetch_add(size - l.size(), Relaxed) + size - l.size();
                PEAK.fetch_max(n, Relaxed);
            } else {
                NOW.fetch_sub(l.size() - size, Relaxed);
            }
        }
        q
    }
}

/// Prints heap now, heap peak since the last mark, and RSS; resets the peak.
pub fn mark(label: &str) {
    let now = NOW.load(Relaxed);
    let peak = PEAK.swap(now, Relaxed);
    let v = vm();
    let (used, reserved) = zones();
    eprintln!(
        "memtrace {label}: heap_mib={} heap_peak_mib={} rss_mib={} reusable_mib={} footprint_mib={} external_mib={} malloc_used_mib={} malloc_reserved_mib={}",
        now >> 20,
        peak >> 20,
        crate::fast::current_rss() >> 20,
        v[11] >> 20,
        v[18] >> 20,
        v[8] >> 20,
        used >> 20,
        reserved >> 20,
    );
}

/// Prints a [mark] every `ms` milliseconds on a background thread.
pub fn sample(ms: u64) {
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            mark(&format!("t={:.1}s", start.elapsed().as_secs_f64()));
        }
    });
}

/// task_vm_info as u64 words: [3] resident, [8] external, [11] reusable,
/// [18] phys_footprint (byte offset 144).
#[cfg(target_os = "macos")]
fn vm() -> [u64; 40] {
    // fast::current_rss declares task_info for another structure.
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: i32, info: *mut u64, count: *mut u32) -> i32;
    }
    let mut buf = [0u64; 40];
    let mut count = 80u32;
    // SAFETY: the buffer is larger than task_vm_info for the count given.
    unsafe { task_info(mach_task_self_, 22, buf.as_mut_ptr(), &mut count) };
    buf
}
#[cfg(not(target_os = "macos"))]
fn vm() -> [u64; 40] {
    [0; 40]
}

/// All malloc zones: bytes in use and bytes the allocator holds.
#[cfg(target_os = "macos")]
fn zones() -> (usize, usize) {
    #[repr(C)]
    struct Stats {
        blocks_in_use: u32,
        size_in_use: usize,
        max_size_in_use: usize,
        size_allocated: usize,
    }
    unsafe extern "C" {
        fn malloc_zone_statistics(zone: *mut std::ffi::c_void, stats: *mut Stats);
    }
    let mut s = Stats {
        blocks_in_use: 0,
        size_in_use: 0,
        max_size_in_use: 0,
        size_allocated: 0,
    };
    // SAFETY: null asks for the sum over all zones.
    unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut s) };
    (s.size_in_use, s.size_allocated)
}
#[cfg(not(target_os = "macos"))]
fn zones() -> (usize, usize) {
    (0, 0)
}

---
name: nivora-asm-perf
description: Processor-level optimization of the Nivora Engine (Rust LAZ→COPC): memory and cache layout, SIMD (NEON/SSE/AVX2) with runtime detection, reading the generated assembly, intrinsics and, only as a last resort, inline asm. Use it to speed up hot loops (scratch codec, Morton/octree, deduplication, LAZ decoding), cut RAM per structure, or find out why a loop does not vectorize. Requires byte-identical COPC output and before/after measurements.
---

# Processor-level optimization: Nivora Engine

Goal: get more speed and less memory out of the hardware without changing a
single byte of output. The order matters: **measure → classify the
bottleneck → change one thing → prove the output is identical → measure
again.**

## 1. Classify the bottleneck before touching code

Run a representative conversion and compare:

```bash
/usr/bin/time -l target/release/nivora convert IN.laz -o OUT.copc.laz --wkt X.wkt --partition --ram-mib 1024 --spill-dir DIR
```

- **Disk**: wall time ≫ CPU time (`user+sys`), low load in `uptime`,
  bytes/s well below what the drive can do. Optimizing CPU does not help
  here; attack the I/O pattern instead (sequential writes, fewer fsyncs,
  fewer bytes).
- **CPU**: `user+sys ≈ wall × cores`. Go to profiling (section 2).
- **Memory**: `peak_rss_mib`, `--features memtrace` (live heap, bytes
  reserved by malloc, histogram of large allocations) and
  `vmmap --summary $PID`. A large gap between live heap and RSS means
  allocator caching or fragmentation, not data structures.

Record the starting numbers (3 runs, median) before changing anything. On a
fanless laptop, alternate old and new builds with pauses between runs:
thermal throttling drifts back-to-back timings.

## 2. Find the hot loop

- macOS: `samply record target/release/nivora convert …` (stack profile;
  `cargo install samply` if missing), or `sample PID 15` for a quick look.
  Linux: `perf record -g`.
- Build with symbols for the profile:
  `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo build --release`.
- Known candidates in the Engine:
  - `fast/spill.rs`: `encode_block` / `decode_block` (per-record zigzag and
    GPS/colour deltas plus the byte transpose in `shuffle`, already NEON on
    aarch64), `Router::walk`, `Seen::insert`, `Grid`.
  - `fast.rs`: `Cloud::split`, code computation. `spread`/`morton` only run
    on the density sample, so they rarely matter.
  - LAZ decoding and encoding (crate `laz`, vendored in `vendor/laz`): about
    80% of CPU on an SSD, sequential per stream.

## 3. Read the generated assembly

```bash
cargo install cargo-show-asm   # once
cargo asm --release --bin nivora "nivora::fast::spill::encode_block" --rust
```

Look for: bounds checks inside the loop (`panic_bounds_check`), loops that
did not vectorize (scalar instructions where you expect `ld1`/`uzp`/`tbl`
on ARM or `vpshufb`/`vpmovzx` on x86), divisions, small `memcpy` calls,
`realloc` inside a loop.

Typical fixes, in order of preference:
1. Rewrite so LLVM vectorizes on its own: `chunks_exact`, `zip` iterators,
   slices pre-cut to the exact length, local accumulators, no dependency
   between iterations.
2. Data layout: structure of arrays (SoA) instead of array of structures,
   hot fields together in one cache line (64 B; 128 B on Apple M),
   `#[repr(C)]`/alignment when it helps, smaller types (u32 instead of
   usize/u64) in structures that exist by the million (`Slot`, extents).
3. Intrinsics through `std::arch` (section 4).
4. `core::arch::asm!` only if intrinsics cannot express the instruction,
   with a `// SAFETY:` comment and a differential test.

## 4. Portable, safe SIMD

Release binaries run on Windows, Linux and macOS (x86-64 and ARM64):
**never** rely on `-C target-cpu=native` in a distributed binary.

- ARM64 (Apple M, Graviton): NEON is part of the aarch64 baseline, so
  `core::arch::aarch64` under `#[cfg(target_arch = "aarch64")]` is fine.
- x86-64: SSE2 is guaranteed; AVX2/BMI2 need runtime detection:

```rust
#[cfg(target_arch = "x86_64")]
if std::arch::is_x86_feature_detected!("avx2") {
    // SAFETY: AVX2 checked above.
    return unsafe { encode_planes_avx2(raw, n, w, out) };
}
encode_planes_scalar(raw, n, w, out)
```

- **Always** keep the scalar version as the reference, plus a test that
  compares scalar and SIMD on random inputs of many sizes (including n=0,
  n=1, lengths that are not multiples of 16/32) and at the extremes
  (i32::MIN, u16::MAX, NaN GPS times as bit patterns).
- Check every range before an unsafe load or store with one `assert!` per
  tile, so the unsafe block stays provably in bounds.
- Morton/`spread`: on x86 with BMI2, `_pdep_u64` replaces the masks; on ARM,
  keep the masks or use a table. Measure: `pdep` is slow on Zen 1/2.

## 5. Memory at the hardware level

- Pages: Apple M uses 16 KiB pages; large buffers aligned to that return
  memory to the system with less fragmentation.
- Reuse large buffers (a pool per size) instead of allocating and freeing
  per batch: fewer page faults, fewer `realloc`s, stable RSS.
- Prefetch (`core::arch::aarch64::_prefetch` / `_mm_prefetch`) only for
  irregular accesses the profile proves hot (for example the octree
  descent).
- Structures that grow with the cloud (occupancy grids, partition indexes,
  extents) must count against the `--ram-mib` budget.

## 6. Proof of equivalence (required)

1. `cargo fmt && cargo clippy --release --all-targets` with no new warnings.
2. `cargo test --release` passes (including `ram.rs`, `partition.rs`,
   `legacy.rs`).
3. Byte-identical output against the previous build on real data: compare
   the COPC SHA-256 (zeroing the GUID at `[58..90]` if it is regenerated) on
   at least one ICGC tile (PF8), one USGS tile (PF1→PF6) and Anoeta or a
   mosaic.
4. If the scratch or checkpoint format is touched, prove old files still
   read back, or bump the state magic.
5. Before/after measurement, 3 runs, median, same idle machine: time,
   `peak_rss_mib` and scratch bytes. Report the numbers honestly, including
   when the gain is small or zero.

## 7. What not to do

- Do not trade correctness for speed: no `unsafe` without a differential
  test, no change to point order or to the octree result.
- Do not optimize what the profile does not show.
- Do not ship binaries built with `target-cpu=native`.
- Do not measure while another heavy conversion is running.

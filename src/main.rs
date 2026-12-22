/// Heap and RSS checkpoint, printed only with `--features memtrace`.
macro_rules! trace {
    ($label:expr) => {
        #[cfg(feature = "memtrace")]
        crate::memtrace::mark($label);
    };
}
mod bench;
mod checkpoint;
mod fast;
mod layered;
mod legacy;
#[cfg(feature = "memtrace")]
mod memtrace;
#[cfg(feature = "memtrace")]
#[global_allocator]
static ALLOC: memtrace::Trace = memtrace::Trace;
mod mosaic;
mod replay;
mod reuse;
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HELP: &str = "nivora convert INPUT.laz --output OUT.copc.laz [--wkt FILE] [--spill-dir DIR] [--fast-spill-dir DIR [--fast-spill-gib 8]] [--node-size 100000] [--packed-mib 1024] [--threads N] [--partition | --compact | --disk] [--ram-mib 1024] [--checkpoint-secs 15] [--resume | --reuse | --plan]\nnivora replay INPUT.laz [--wkt FILE] [--shift-x METRES] [--compact | --partition]\nnivora bench [INPUT.laz] [--size-gb N] [--ram-mib 1024] [--work DIR] [--wkt FILE] [--no-kill] [--no-untwine] [--yes]";

fn check(path: &Path, n: u64) -> Result<()> {
    let mut f = fs::File::open(path)?;
    f.seek(SeekFrom::Start(247))?;
    let mut b = [0; 8];
    f.read_exact(&mut b)?;
    if u64::from_le_bytes(b) != n {
        return Err("point count mismatch".into());
    }
    f.seek(SeekFrom::Start(375))?;
    let mut vlr = [0; 20];
    f.read_exact(&mut vlr)?;
    if &vlr[2..7] != b"copc\0" || vlr[18..] != [1, 0] {
        return Err("missing COPC info".into());
    }
    Ok(())
}
fn run() -> Result<()> {
    let mut resume = false;
    let (mut plan, mut reuse) = (false, false);
    let mut budget = 1024u64;
    let mut ram = None::<u64>;
    let mut threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(256);
    let mut compact = false;
    let mut disk_only = false;
    let mut partition = false;
    let mut interval = 15u64;
    // A copy named nivora-bench always runs the benchmark, so it works from
    // a double click and takes the bench options directly.
    let all: Vec<String> = env::args().skip(1).collect();
    let named_bench = env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().contains("bench")))
        .unwrap_or(false);
    if all.first().map(String::as_str) == Some("bench") {
        return bench::run(&all[1..]);
    }
    // Benchmark input: `nivora mosaic TILE.laz OUT.laz COPIES` lays out
    // translated copies of a tile, as the bench does, and keeps the file.
    if all.first().map(String::as_str) == Some("mosaic") {
        let [_, input, output, copies] = all.as_slice() else {
            return Err("nivora mosaic TILE.laz OUT.laz COPIES".into());
        };
        let copies: u64 = copies.parse()?;
        let columns = (copies as f64).sqrt().ceil() as u64;
        let points = mosaic::mosaic(Path::new(input), Path::new(output), copies, columns)?;
        println!("{points} points");
        return Ok(());
    }
    // The benchmark starts its conversions through this same executable.
    let subcommand = matches!(all.first().map(String::as_str), Some("convert" | "replay"));
    if named_bench && !subcommand {
        return bench::run(&all);
    }
    let mut args = all.into_iter();
    let action = args.next();
    let replay = action.as_deref() == Some("replay");
    match action.as_deref() {
        Some("convert" | "replay") => (),
        Some("--help" | "-h") => {
            println!("{HELP}");
            return Ok(());
        }
        _ => return Err(HELP.into()),
    }
    let mut shift = 0.0f64;
    let input = PathBuf::from(args.next().ok_or(HELP)?);
    let (mut output, mut wkt, mut spill, mut size) = (None, None, None, 100000u32);
    // A faster drive for the first scratch segments, and its quota.
    let (mut fast_spill, mut fast_gib) = (None::<PathBuf>, 8f64);
    while let Some(k) = args.next() {
        match k.as_str() {
            "--disk" => {
                disk_only = true;
                continue;
            }
            "--compact" => {
                compact = true;
                continue;
            }
            "--partition" => {
                partition = true;
                continue;
            }
            "--plan" => {
                plan = true;
                continue;
            }
            "--resume" => {
                resume = true;
                reuse = true;
                continue;
            }
            "--reuse" => {
                reuse = true;
                continue;
            }
            _ => (),
        }
        let v = args.next().ok_or(HELP)?;
        match k.as_str() {
            "--output" | "-o" => output = Some(PathBuf::from(v)),
            "--shift-x" if replay => shift = v.parse()?,
            "--packed-mib" => budget = v.parse()?,
            "--threads" => threads = v.parse()?,
            "--ram-mib" => ram = Some(v.parse()?),
            "--checkpoint-secs" => interval = v.parse()?,
            "--wkt" => wkt = Some(fs::read_to_string(v)?),
            "--spill-dir" => spill = Some(PathBuf::from(v)),
            "--fast-spill-dir" => fast_spill = Some(PathBuf::from(v)),
            "--fast-spill-gib" => {
                fast_gib = v.parse()?;
                if !(fast_gib.is_finite() && fast_gib >= 0.) {
                    return Err(HELP.into());
                }
            }
            "--node-size" => size = v.parse()?,
            _ => return Err(HELP.into()),
        }
    }
    if replay && (output.is_some() || reuse || plan || !shift.is_finite() || shift.abs() > 1e7) {
        return Err(HELP.into());
    }
    let out = if replay {
        PathBuf::from("discard.copc.laz")
    } else {
        output.ok_or(HELP)?
    };
    if size == 0 || !out.to_string_lossy().ends_with(".copc.laz") {
        return Err(HELP.into());
    }
    if (plan && reuse) || compact as u8 + disk_only as u8 + partition as u8 > 1 {
        return Err(HELP.into());
    }
    if !replay && !plan && !reuse && out.try_exists()? {
        return Err("destination already exists".into());
    }
    let parent = out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let start = Instant::now();
    // Fail on a missing CRS before any legacy rewrite spends time on the input.
    if wkt.is_none() {
        let r = las::Reader::from_path(&input)?;
        if r.header().get_wkt_crs_bytes().is_none() {
            return Err(missing_wkt(r.header()).into());
        }
    }
    // COPC needs point formats 6-8: legacy clouds are rewritten first, into a
    // staged LAZ next to the scratch files that a resumed run reuses.
    let name = out
        .file_name()
        .map_or("out".into(), |n| n.to_string_lossy());
    let input = match legacy::stage(
        &input,
        spill.as_deref().unwrap_or(parent),
        &name,
        threads.clamp(1, 256),
    )? {
        Some(staged) => {
            *STAGED.lock().unwrap() = Some(staged.clone());
            staged
        }
        None => input,
    };
    // A compact run can revisit any source block after the first pass.
    let original = fs::metadata(&input)?;
    let reader = las::Reader::from_path(&input)?;
    let h = reader.header();
    let n = h.number_of_points();
    if n == 0 {
        return Err("empty cloud".into());
    }
    let fmt = h.point_format();
    if h.version() != las::Version::new(1, 4) || !fmt.is_extended || fmt.has_waveform {
        return Err("requires LAS 1.4 point format 6, 7 or 8".into());
    }
    let base = (fmt.len() - fmt.extra_bytes) as usize;
    if !matches!(base, 30 | 36 | 38) {
        return Err("unsupported record width".into());
    }
    let embedded = h
        .all_vlrs()
        .find(|v| v.user_id == "LASF_Projection" && v.record_id == 2112)
        .map(|v| std::str::from_utf8(&v.data))
        .transpose()?
        .map(|s| s.trim_end_matches('\0').trim())
        .filter(|s| !s.is_empty());
    let crs = embedded
        .or(wkt.as_deref())
        .ok_or_else(|| missing_wkt(h))?
        .trim();
    if !crs.contains('[') || !crs.ends_with(']') || crs.contains('\0') {
        return Err("invalid WKT".into());
    }
    let record_bytes = n
        .checked_mul(fmt.len() as u64)
        .ok_or("record size overflow")?;
    if threads == 0 || threads > 256 {
        return Err("threads must be 1..256".into());
    }
    if let Some(mib) = ram {
        if mib < 128 {
            return Err("--ram-mib needs at least 128".into());
        }
        if mib < 512 && (disk_only || compact) {
            return Err("--disk and --compact need --ram-mib 512 or more".into());
        }
        budget = budget.min((mib - 128).saturating_mul(4) / 5);
        // Inputs above the packed budget take the single-pass partition route.
        // Choose --compact instead when temporary disk space is scarce.
        if !disk_only && !compact && record_bytes > budget.saturating_mul(1048576) {
            partition = true;
        }
        if partition || mib < 512 {
            threads = threads.min(fast::spill::workers(mib, fmt.len() as usize, size as usize));
        } else {
            // Measured on the other routes: about 22 MiB of resident memory
            // per thread for 36-byte records.
            let mebibytes = |records: u64| (fmt.len() as u64 * records).div_ceil(1048576);
            let per_lane = 16 + 2 * (mebibytes(100_000) + mebibytes(size as u64));
            threads = threads.min(((mib - 320) / per_lane).max(1) as usize);
        }
        if partition {
            fast::one_heap();
        }
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build_global()?;
    let packed = !disk_only
        && !compact
        && !partition
        && record_bytes <= budget.saturating_mul(1048576)
        && n <= u32::MAX as u64
        && h.version() == las::Version::new(1, 4);
    if !packed && (fmt.len() as u64 * size as u64 > 64 * 1024 * 1024 || fmt.len() > 1024) {
        return Err("disk mode requires records <= 1024 bytes and nodes <= 64 MiB".into());
    }
    let route = if packed {
        "memory"
    } else if partition {
        "partition"
    } else if compact {
        "compact"
    } else {
        "disk"
    };
    let subtree = fast::subtree_bytes(ram, fmt.len() as usize, size as usize);
    let mut budgets = fast::spill::Budgets::new(
        ram,
        fmt.len() as usize,
        size as usize,
        rayon::current_num_threads(),
    );
    // Test hooks: shrink the budgets so small inputs exercise every path.
    let hook = |name: &str, v: usize| {
        std::env::var(name)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(v)
    };
    budgets.pool = hook("NIVORA_POOL_BYTES", budgets.pool);
    budgets.part = hook("NIVORA_PARTITION_POINTS", budgets.part);
    budgets.idle = hook("NIVORA_GRID_IDLE", budgets.idle);
    let (pool, part) = (budgets.pool, budgets.part);
    if partition && part > u32::MAX as usize / 2 {
        return Err("partition budget too large".into());
    }
    // Fast segments of a run go to a directory named after its scratch
    // directory, so runs that share a fast drive never meet.
    let fast_of = |dir: &Path| {
        fast_spill.as_ref().map(|f| {
            let name = dir.file_name().unwrap_or("scratch".as_ref());
            (f.join(name), (fast_gib * (1u64 << 30) as f64) as u64)
        })
    };
    let scratch = |dir: PathBuf, state: Option<PathBuf>, signature: [u8; 32]| fast::spill::Config {
        fast: fast_of(&dir),
        dir,
        state,
        signature,
        budgets,
        interval: std::time::Duration::from_secs(interval),
        ram: ram.map(|mib| mib as usize * 1024 * 1024),
    };
    if plan {
        println!(
            "{}",
            serde_json::json!({"global_index_bits":64,"subtree_record_budget":subtree,"partition_points":part,"buffer_pool_bytes":pool,"engine":env!("CARGO_PKG_VERSION"),"points":n,"record_bytes":record_bytes,"packed_budget_mib":budget,"route":route,"node_size":size,"threads":rayon::current_num_threads()})
        );
        return Ok(());
    }
    if replay {
        let mut sink = replay::Counter::default();
        let dir = partition
            .then(|| {
                tempfile::Builder::new()
                    .prefix(".nivora-partitions-")
                    .tempdir_in(spill.as_deref().unwrap_or(parent))
            })
            .transpose()?;
        fast::convert(
            &input,
            &mut sink,
            h,
            crs,
            size as usize,
            None,
            (!packed).then(|| spill.as_deref().unwrap_or(parent)),
            shift,
            compact,
            subtree,
            dir.as_ref()
                .map(|d| scratch(d.path().to_owned(), None, [0; 32])),
        )?;
        println!(
            "{}",
            serde_json::json!({"points":n,"output_bytes":sink.len,"shift_x":shift,"route":route})
        );
        return Ok(());
    }
    if partition && resume {
        return resume_partition(
            &input,
            &out,
            parent,
            spill.as_deref(),
            h,
            crs,
            size,
            ram,
            start,
            &scratch,
        );
    }
    let mut cache = None;
    let job = if reuse {
        let job = reuse::Job::start(&input, &out, crs, size, route)?;
        if resume
            && (!out.try_exists()?
                || out
                    .with_extension("laz.checkpoints")
                    .join("manifest.json")
                    .is_file())
        {
            let c = checkpoint::Cache::open(&out, parent, &job.key)?;
            let pending = c.dir.join("pending.json");
            if out.try_exists()? && !job.receipt_exists()? && pending.is_file() {
                job.recover_receipt(&out, &pending, n)?;
            }
            cache = Some(c);
        }
        if job.hit(&out)? {
            if let Some(c) = &cache {
                c.finish()
            }
            check(&out, n)?;
            println!("reused verified output: {n} points");
            return Ok(());
        }
        Some(job)
    } else {
        None
    };
    let temp = tempfile::Builder::new()
        .prefix(".nivora-tmp-")
        .suffix(".copc.laz")
        .tempfile_in(cache.as_ref().map_or(parent, |c| c.dir.as_path()))?
        .into_temp_path();
    let disk = (!packed).then(|| spill.as_deref().unwrap_or(parent));
    let dir = partition
        .then(|| {
            tempfile::Builder::new()
                .prefix(".nivora-partitions-")
                .tempdir_in(spill.as_deref().unwrap_or(parent))
        })
        .transpose()?;
    fast::convert(
        &input,
        fs::File::create(&temp)?,
        h,
        crs,
        size as usize,
        cache.as_ref(),
        disk,
        0.,
        compact,
        subtree,
        dir.as_ref()
            .map(|d| scratch(d.path().to_owned(), None, [0; 32])),
    )?;
    drop(dir);
    if compact {
        let current = fs::metadata(&input)?;
        if original.len() != current.len() || original.modified()? != current.modified()? {
            return Err("input changed during compact conversion".into());
        }
    }
    check(&temp, n)?;
    let bytes = fs::metadata(&temp)?.len();
    if let Some(job) = job.as_ref() {
        let receipt = job.prepare(&temp, parent)?;
        if let Some(c) = &cache {
            fs::OpenOptions::new().write(true).open(&temp)?.sync_all()?;
            let mut pending = tempfile::Builder::new()
                .prefix(".nivora-tmp-")
                .tempfile_in(&c.dir)?;
            std::io::copy(&mut receipt.reopen()?, &mut pending)?;
            pending.as_file().sync_all()?;
            pending.persist(c.dir.join("pending.json"))?;
        }
        temp.persist_noclobber(&out)?;
        job.finish(receipt)?;
        if let Some(c) = &cache {
            c.finish()
        }
    } else {
        temp.persist_noclobber(&out)?;
    }
    println!(
        "{n} points, {bytes} bytes, {:.3} s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
// Resumable single-pass conversion. Partitions, progress and the partial
// output live in the checkpoint directory until the result is published.
#[allow(clippy::too_many_arguments)]
fn resume_partition(
    input: &Path,
    out: &Path,
    parent: &Path,
    spill: Option<&Path>,
    h: &las::Header,
    crs: &str,
    size: u32,
    ram: Option<u64>,
    start: Instant,
    scratch: &dyn Fn(PathBuf, Option<PathBuf>, [u8; 32]) -> fast::spill::Config,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let n = h.number_of_points();
    let mut lock_path = out.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    lock.try_lock()
        .map_err(|e| format!("cannot lock destination: {e}"))?;
    let key = serde_json::json!({"engine":env!("CARGO_PKG_VERSION"),"input":reuse::fingerprint(input)?,"wkt_sha256":format!("{:x}",Sha256::digest(crs.as_bytes())),"node_size":size,"route":"partition","ram_mib":ram});
    let ckpt = out.with_extension("laz.checkpoints");
    if out.try_exists()? && !ckpt.try_exists()? {
        return Err("destination already exists".into());
    }
    let cache = checkpoint::Cache::open(out, parent, &key)?;
    let name = out.file_name().ok_or(HELP)?.to_string_lossy().into_owned();
    let dir = match spill {
        Some(d) => d.join(format!("{name}.partitions")),
        None => cache.dir.clone(),
    };
    let fast_dir = scratch(dir.clone(), None, [0; 32]).fast.map(|(d, _)| d);
    let clean = |cache: &checkpoint::Cache| -> std::io::Result<()> {
        for d in [Some(&dir), Some(&cache.dir), fast_dir.as_ref()]
            .into_iter()
            .flatten()
        {
            if !d.try_exists()? {
                continue;
            }
            for entry in fs::read_dir(d)? {
                let p = entry?.path();
                let f = p.file_name().unwrap().to_string_lossy().into_owned();
                let numbered = |prefix: &str| {
                    f.strip_prefix(prefix)
                        .is_some_and(|s| s.parse::<u32>().is_ok())
                };
                if numbered("s-")
                    || numbered("l-")
                    || [
                        "state",
                        "state.tmp",
                        "entries",
                        "out.partial",
                        "done",
                        "manifest.json",
                    ]
                    .contains(&f.as_str())
                {
                    fs::remove_file(p)?;
                }
            }
            fs::remove_dir(d)?;
        }
        Ok(())
    };
    let done = cache.dir.join("done");
    let partial = cache.dir.join("out.partial");
    if out.try_exists()? {
        // Published earlier. Only the cleanup was interrupted.
        if !done.is_file() {
            return Err("destination already exists".into());
        }
        check(out, n)?;
        clean(&cache)?;
        println!("reused completed output: {n} points");
        return Ok(());
    }
    fs::create_dir_all(&dir)?;
    if !done.is_file() {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&partial)?;
        fast::convert(
            input,
            file,
            h,
            crs,
            size as usize,
            None,
            Some(parent),
            0.,
            false,
            0,
            Some(scratch(
                dir.clone(),
                Some(cache.dir.join("state")),
                cache.signature(),
            )),
        )?;
        check(&partial, n)?;
        fast::fsync(&fs::OpenOptions::new().write(true).open(&partial)?)?;
        let marker = fs::File::create(&done)?;
        fast::fsync(&marker)?;
    }
    let bytes = fs::metadata(&partial)?.len();
    fs::rename(&partial, out)?;
    fast::sync_dir(parent)?;
    clean(&cache)?;
    drop(lock);
    let _ = fs::remove_file(&lock_path);
    println!(
        "{n} points, {bytes} bytes, {:.3} s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
/// Explains a missing CRS, naming the EPSG code of GeoTIFF keys when present.
fn missing_wkt(h: &las::Header) -> String {
    let epsg = h
        .get_geotiff_crs()
        .ok()
        .flatten()
        .and_then(|g| g.get_projected_crs_geo_key_value());
    match epsg {
        Some(code) => format!(
            "missing WKT: the file names EPSG:{code} in GeoTIFF keys; supply --wkt with that CRS (for example the WKT from https://epsg.io/{code}.wkt)"
        ),
        None => "missing WKT, supply --wkt with verified CRS".into(),
    }
}

/// Staged copy of a legacy input, removed once the conversion succeeds.
static STAGED: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// macOS keeps freed large blocks in a per-process cache. With the
/// conversion's steady churn of multi-megabyte buffers, that cache held about
/// 180 MiB of dirty pages at a 512 MiB ceiling: a quarter of the resident
/// size, none of it live. The cache is read from the environment when the
/// allocator starts, so a conversion re-executes itself once without it.
/// The process keeps its ID; output is unchanged. NIVORA_KEEP_MALLOC_CACHE=1
/// opts out.
#[cfg(target_os = "macos")]
fn without_large_malloc_cache() {
    use std::os::unix::process::CommandExt;
    let converting = matches!(env::args().nth(1).as_deref(), Some("convert" | "replay"));
    if !converting
        || env::var_os("MallocLargeCache").is_some()
        || env::var_os("NIVORA_KEEP_MALLOC_CACHE").is_some()
    {
        return;
    }
    if let Ok(exe) = env::current_exe() {
        // exec only returns on failure; then run with the cache as before.
        let _ = std::process::Command::new(exe)
            .args(env::args_os().skip(1))
            .env("MallocLargeCache", "0")
            .exec();
    }
}

fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    without_large_malloc_cache();
    #[cfg(feature = "memtrace")]
    memtrace::sample(1000);
    let code = match run() {
        Ok(()) => {
            #[cfg(feature = "memtrace")]
            memtrace::report();
            if let Some(path) = STAGED.lock().unwrap().take() {
                legacy::discard(&path);
            }
            // Read by tests and benchmarks that check the --ram-mib ceiling.
            let peak = fast::peak_rss();
            let converted = matches!(env::args().nth(1).as_deref(), Some("convert" | "replay"));
            if peak > 0 && converted {
                eprintln!("peak_rss_mib={}", peak >> 20);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("nivora: {e}");
            ExitCode::FAILURE
        }
    };
    // Keep a double-clicked console window open until the user has read it.
    if cfg!(windows)
        && env::args().len() == 1
        && std::io::IsTerminal::is_terminal(&std::io::stdin())
    {
        eprint!("Press Enter to close. ");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    code
}

//! `nivora bench`: a self-contained benchmark that anyone can run on their
//! own machine and send back as one HTML file.
//!
//! 1. Optionally replicates a LAZ tile into a larger LAZ (no recompression).
//! 2. Converts it under a `--ram-mib` ceiling, recording time, peak resident
//!    memory and peak disk use.
//! 3. Kills a resumable conversion with SIGKILL / TerminateProcess, resumes
//!    it and checks that the output matches the clean run byte for byte.
//! 4. Validates the COPC: header count, COPC info and the full hierarchy.
//! 5. If `untwine` is on the PATH, runs it on the same input for comparison.
//! 6. Writes `report.json` and `report.html` in the work directory.
//!
//! Every conversion keeps checkpoints, so a bench cut short by a power cut or
//! a sleeping laptop continues with `--resume`. When the work directory is on
//! the same volume as the program, the program first copies itself to the
//! system temporary directory and runs from there: a removable drive that is
//! unmounted and mounted again would otherwise take the running code with it.
use crate::{Result, mosaic};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, IsTerminal, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const GIB: u64 = 1 << 30;
const HELP: &str = "nivora bench [INPUT.laz] [--size-gb N] [--ram-mib 1024] [--work DIR] [--wkt FILE] [--no-kill] [--no-untwine] [--resume] [--yes]";
/// Checkpoint interval of the clean run: often enough that an interruption
/// costs little, rarely enough not to change its time.
const CLEAN_CHECKPOINT_SECS: &str = "30";
/// Set in the copy that runs from the temporary directory; holds the original.
const RELOCATED: &str = "NIVORA_BENCH_FROM";

struct Options {
    input: Option<PathBuf>,
    size_gb: Option<f64>,
    ram: u64,
    work: Option<PathBuf>,
    wkt: Option<PathBuf>,
    kill: bool,
    untwine: bool,
    resume: bool,
    yes: bool,
}

fn parse(args: &[String]) -> Result<Options> {
    let mut o = Options {
        input: None,
        size_gb: None,
        ram: 1024,
        work: None,
        wkt: None,
        kill: true,
        untwine: true,
        resume: false,
        yes: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("{a} needs a value\n{HELP}"))
        };
        match a.as_str() {
            "--size-gb" => o.size_gb = Some(value()?.parse()?),
            "--ram-mib" => o.ram = value()?.parse()?,
            "--work" => o.work = Some(value()?.into()),
            "--wkt" => o.wkt = Some(value()?.into()),
            "--no-kill" => o.kill = false,
            "--no-untwine" => o.untwine = false,
            "--resume" => o.resume = true,
            "--yes" | "-y" => o.yes = true,
            "-h" | "--help" => return Err(HELP.into()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}\n{HELP}").into()),
            s => o.input = Some(s.into()),
        }
    }
    if o.ram < 128 {
        return Err("--ram-mib must be at least 128".into());
    }
    Ok(o)
}

/// First `.laz` next to the executable or in the current directory.
fn find_input() -> Option<PathBuf> {
    let mut dirs = vec![];
    if let Some(d) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
    {
        dirs.push(d);
    }
    dirs.extend(std::env::current_dir().ok());
    for d in dirs {
        let mut found: Vec<PathBuf> = fs::read_dir(&d)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase());
                name.is_some_and(|n| n.ends_with(".laz") && !n.ends_with(".copc.laz"))
            })
            .collect();
        found.sort();
        if let Some(p) = found.into_iter().next() {
            return Some(p);
        }
    }
    None
}

pub fn run(args: &[String]) -> Result<()> {
    let o = parse(args)?;
    let input = match o.input.clone().or_else(find_input) {
        Some(p) => p,
        None => {
            return Err(format!(
                "no input LAZ. Put a .laz tile next to this program or run:\n{HELP}"
            )
            .into());
        }
    };
    let input = fs::canonicalize(&input).map_err(|e| format!("{}: {e}", input.display()))?;
    let work = match &o.work {
        Some(w) => w.clone(),
        None => input.with_file_name("nivora-bench-report"),
    };
    fs::create_dir_all(&work)?;
    let work = fs::canonicalize(&work)?;
    let _copy = run_from_temp(&work)?;
    let previous: Value = if o.resume {
        fs::read(work.join("report.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let machine = machine(&work);
    let header = las::Reader::from_path(&input)?.header().clone();
    let tile_points = header.number_of_points();
    let tile_bytes = fs::metadata(&input)?.len();
    let free = machine["disk_free_bytes"].as_u64().unwrap_or(0);

    // Space: input + about 1.3x scratch + 1.1x output, plus 5 GB of headroom.
    let fits = |bytes: f64| bytes * 3.5 + 5.0 * GIB as f64 <= free as f64;
    let wanted = o.size_gb.map(|g| g * GIB as f64);
    let target = match wanted {
        Some(b) => b,
        None => [80.0, 40.0, 20.0, 10.0, 5.0, 1.0]
            .into_iter()
            .map(|g| g * GIB as f64)
            .find(|&b| fits(b))
            .unwrap_or(tile_bytes as f64),
    };
    let copies = ((target / tile_bytes as f64).round() as u64).max(1);
    let can_mosaic = mosaic::supported(&input).unwrap_or(false);
    let copies = if can_mosaic { copies } else { 1 };
    let planned = copies * tile_bytes;
    println!("Nivora bench {}", env!("CARGO_PKG_VERSION"));
    println!(
        "Machine: {} · {} threads · {:.1} GiB RAM · {:.1} GB free in {}",
        machine["cpu"].as_str().unwrap_or("?"),
        machine["threads"],
        machine["ram_bytes"].as_u64().unwrap_or(0) as f64 / GIB as f64,
        free as f64 / 1e9,
        work.display()
    );
    println!(
        "Input: {} · {} points · {:.2} GB",
        input.display(),
        tile_points,
        tile_bytes as f64 / 1e9
    );
    if copies > 1 {
        println!(
            "Plan: build a {:.1} GB LAZ from {copies} translated copies, convert it with --ram-mib {}, kill and resume, validate.",
            planned as f64 / 1e9,
            o.ram
        );
    } else {
        if !can_mosaic {
            println!(
                "This tile cannot be replicated (needs LAS 1.4 PF6-8 with 50,000-point chunks); it is converted as is."
            );
        }
        println!(
            "Plan: convert with --ram-mib {}, kill and resume, validate.",
            o.ram
        );
    }
    if !fits(planned as f64) {
        println!(
            "Warning: about {:.0} GB of free disk is recommended for this size.",
            (planned as f64 * 3.5 + 5.0 * GIB as f64) / 1e9
        );
    }
    if !o.yes && std::io::stdin().is_terminal() {
        print!("Press Enter to start, or Ctrl+C to cancel. ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
    }

    let mut report = json!({
        "engine": env!("CARGO_PKG_VERSION"),
        "date_unix": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs(),
        "machine": machine,
        "ram_mib": o.ram,
        "tile": {"path": input.display().to_string(), "points": tile_points, "bytes": tile_bytes},
    });
    let save = |report: &Value| -> Result<()> {
        fs::write(work.join("report.json"), serde_json::to_vec_pretty(report)?)?;
        fs::write(work.join("report.html"), html(report))?;
        Ok(())
    };

    let source = if copies > 1 {
        let big = work.join(format!("mosaic-{copies}.laz"));
        let kept = &previous["mosaic"];
        if kept["copies"].as_u64() == Some(copies)
            && kept["bytes"].as_u64().is_some()
            && fs::metadata(&big).ok().map(|m| m.len()) == kept["bytes"].as_u64()
        {
            println!("Reusing {} …", big.display());
            report["mosaic"] = kept.clone();
            big
        } else {
            mosaic_fresh(&input, big, copies, &mut report)?
        }
    } else {
        input.clone()
    };
    let points = las::Reader::from_path(&source)?.header().number_of_points();

    let source_bytes = fs::metadata(&source)?.len();
    report["input"] = json!({"points": points, "bytes": source_bytes, "replicated": copies > 1});
    save(&report)?;

    let exe = std::env::current_exe()?;
    let out = work.join("out.copc.laz");
    let tmp = work.join("tmp");
    let wkt_args: Vec<String> = match &o.wkt {
        Some(w) => vec!["--wkt".into(), w.display().to_string()],
        None if has_crs(&header) => vec![],
        None => {
            let local = work.join("local.wkt");
            fs::write(
                &local,
                "LOCAL_CS[\"Nivora bench\",LOCAL_DATUM[\"Local\",0],UNIT[\"metre\",1]]",
            )?;
            vec!["--wkt".into(), local.display().to_string()]
        }
    };
    let convert = |checkpoint_secs: &str| -> Command {
        let mut c = Command::new(&exe);
        c.arg("convert")
            .arg(&source)
            .arg("-o")
            .arg(&out)
            .args(&wkt_args)
            .args(["--ram-mib", &o.ram.to_string()])
            .arg("--spill-dir")
            .arg(&tmp)
            .args(["--resume", "--checkpoint-secs", checkpoint_secs]);
        c
    };
    let reset = || -> Result<()> {
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp)?;
        let _ = fs::remove_file(&out);
        let mut lock = out.as_os_str().to_owned();
        lock.push(".lock");
        let _ = fs::remove_file(lock);
        let _ = fs::remove_dir_all(checkpoints(&out));
        // A resumable run leaves a receipt that would refuse a missing output.
        let mut receipt = out.as_os_str().to_owned();
        receipt.push(".nivora.json");
        let _ = fs::remove_file(receipt);
        Ok(())
    };

    // 1. Optional untwine run, first, so its memory is measured on its own.
    if o.untwine
        && let Some(untwine) = which("untwine")
    {
        reset()?;
        println!("untwine on the same input …");
        let mut c = Command::new(&untwine);
        c.arg("-i")
            .arg(&source)
            .arg("-o")
            .arg(&out)
            .arg("--temp_dir")
            .arg(&tmp);
        let r = measure(
            c,
            &[tmp.clone(), out.clone()],
            None,
            &work.join("untwine.log"),
        )?;
        let mut row = r.json();
        if r.ok && out.exists() {
            row["output_bytes"] = json!(fs::metadata(&out)?.len());
            row["validation"] = validate(&out, points);
        }
        println!("  {}", r.line());
        report["untwine"] = row;
        save(&report)?;
    }

    // 2. Clean conversion under the RAM ceiling. It keeps checkpoints like
    // any other run; after an interruption `--resume` continues it, and its
    // time is then reported as not comparable.
    // Checkpoints mean nothing without the scratch they describe.
    let continued = o.resume && checkpoints(&out).is_dir() && tmp.is_dir();
    if !continued {
        reset()?;
    }
    println!(
        "Nivora, clean run{} …",
        if continued { ", continued" } else { "" }
    );
    let clean = measure(
        convert(CLEAN_CHECKPOINT_SECS),
        &[tmp.clone(), out.clone()],
        None,
        &work.join("clean.log"),
    )?;
    println!("  {}", clean.line());
    let mut row = clean.json();
    row["checkpoint_secs"] = json!(CLEAN_CHECKPOINT_SECS.parse::<u64>()?);
    if continued {
        row["continued_after_interruption"] = json!(true);
        row["time_comparable"] = json!(false);
    }
    if !clean.ok {
        report["nivora"] = row;
        save(&report)?;
        return Err(format!(
            "conversion failed, see {}",
            work.join("clean.log").display()
        )
        .into());
    }
    row["output_bytes"] = json!(fs::metadata(&out)?.len());
    row["validation"] = validate(&out, points);
    let reference = normhash(&out)?;
    row["normalized_sha256"] = json!(reference);
    row["under_ceiling"] = json!(clean.self_peak.is_some_and(|p| p <= o.ram << 20));
    report["nivora"] = row;
    save(&report)?;

    // 3. Kill and resume. The clean output is removed first to save disk.
    if o.kill {
        reset()?;
        // Each kill comes 35% of a clean run after the (re)start, so the first
        // lands in the first pass and the second after resuming from it.
        let after = Duration::from_secs_f64(clean.seconds * 0.35);
        let mut kills = vec![];
        let mut total = 0.0;
        let mut peak = 0u64;
        let mut finished = None;
        for i in 0..2 {
            println!("Resumable run, killed after {:.0} s …", after.as_secs_f64());
            let r = measure(
                convert("5"),
                &[tmp.clone(), out.clone()],
                Some(after),
                &work.join(format!("kill{i}.log")),
            )?;
            total += r.seconds;
            peak = peak.max(r.self_peak.unwrap_or(r.child_peak));
            kills.push(json!({"after_seconds": after.as_secs_f64(), "killed": r.killed}));
            if !r.killed {
                finished = Some(r);
                break;
            }
        }
        let r = match finished {
            Some(r) => r,
            None => {
                println!("Resuming to the end …");
                let r = measure(
                    convert("5"),
                    &[tmp.clone(), out.clone()],
                    None,
                    &work.join("resume.log"),
                )?;
                total += r.seconds;
                peak = peak.max(r.self_peak.unwrap_or(r.child_peak));
                r
            }
        };
        let mut row =
            json!({"kills": kills, "seconds_total": total, "peak_rss_bytes": peak, "ok": r.ok});
        if r.ok && out.exists() {
            let h = normhash(&out)?;
            row["matches_clean_run"] = json!(h == reference);
            row["validation"] = validate(&out, points);
            println!(
                "  resumed output identical to clean run: {}",
                h == reference
            );
        }
        report["resume"] = row;
        save(&report)?;
    }
    reset()?;
    let _ = fs::remove_dir_all(&tmp);
    if copies > 1 {
        let _ = fs::remove_file(&source);
    }
    save(&report)?;
    println!("Report: {}", work.join("report.html").display());
    Ok(())
}

fn mosaic_fresh(input: &Path, big: PathBuf, copies: u64, report: &mut Value) -> Result<PathBuf> {
    let _ = fs::remove_file(&big);
    println!("Building {} …", big.display());
    let t = Instant::now();
    let points = mosaic::mosaic(input, &big, copies, (copies as f64).sqrt().ceil() as u64)?;
    report["mosaic"] = json!({"copies": copies, "points": points, "bytes": fs::metadata(&big)?.len(), "seconds": t.elapsed().as_secs_f64()});
    Ok(big)
}

fn checkpoints(out: &Path) -> PathBuf {
    let mut cp = out.as_os_str().to_owned();
    cp.push(".checkpoints");
    PathBuf::from(cp)
}

/// Volume identity of a path: the device on Unix, the drive prefix elsewhere.
fn volume(p: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(p).ok().map(|m| m.dev().to_string())
    }
    #[cfg(not(unix))]
    {
        let p = fs::canonicalize(p).ok()?;
        p.components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
    }
}

/// The program must not live on the volume it fills with work, unless the
/// temporary directory is on that volume too and there is nowhere better.
fn should_copy(exe: Option<String>, work: Option<String>, temp: Option<String>) -> bool {
    match (exe, work, temp) {
        (Some(e), Some(w), Some(t)) => e == w && t != w,
        _ => false,
    }
}

/// Deletes the temporary copy of the program when the bench ends.
struct TempCopy(PathBuf);
impl Drop for TempCopy {
    fn drop(&mut self) {
        // Unix lets a running program delete its own file; Windows does not,
        // and the copy then stays in the temporary directory.
        let _ = fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
}

/// Restart the bench from a copy in the temporary directory when the program
/// sits on the work volume. Returns the guard of the copy in that restarted
/// process, and never returns in the original one.
fn run_from_temp(work: &Path) -> Result<Option<TempCopy>> {
    let exe = std::env::current_exe()?;
    if std::env::var_os(RELOCATED).is_some() {
        return Ok(Some(TempCopy(exe)));
    }
    let temp = std::env::temp_dir();
    if !should_copy(volume(&exe), volume(work), volume(&temp)) {
        return Ok(None);
    }
    let dir = temp.join(format!("nivora-bench-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let copy = dir.join(exe.file_name().ok_or("program has no file name")?);
    fs::copy(&exe, &copy)?;
    println!(
        "Running from {} so that the work volume can be unmounted without stopping the program.",
        copy.display()
    );
    let mut c = Command::new(&copy);
    c.args(std::env::args_os().skip(1)).env(RELOCATED, &exe);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = c.exec();
        let _ = fs::remove_dir_all(&dir);
        Err(format!("cannot start {}: {e}", copy.display()).into())
    }
    #[cfg(not(unix))]
    {
        let status = c.status()?;
        let _ = fs::remove_dir_all(&dir);
        std::process::exit(status.code().unwrap_or(1));
    }
}

#[test]
fn copies_only_off_the_work_volume() {
    let s = |v: &str| Some(v.to_owned());
    assert!(should_copy(s("ssd"), s("ssd"), s("internal")));
    assert!(!should_copy(s("internal"), s("ssd"), s("internal")));
    assert!(!should_copy(s("ssd"), s("ssd"), s("ssd")));
    assert!(!should_copy(None, s("ssd"), s("internal")));
}

fn has_crs(h: &las::Header) -> bool {
    h.all_vlrs()
        .any(|v| v.user_id == "LASF_Projection" && v.record_id == 2112 && v.data.len() > 8)
}

fn which(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(&exe))
            .find(|p| p.is_file())
    })
}

struct Run {
    ok: bool,
    seconds: f64,
    /// Peak the converter reported for itself (`peak_rss_mib=`).
    self_peak: Option<u64>,
    /// Peak resident size of the child as seen by the operating system.
    child_peak: u64,
    disk_peak: u64,
    killed: bool,
}
impl Run {
    fn json(&self) -> Value {
        json!({"ok": self.ok, "seconds": self.seconds, "peak_rss_bytes": self.self_peak.unwrap_or(self.child_peak), "os_peak_rss_bytes": self.child_peak, "disk_peak_bytes": self.disk_peak, "killed": self.killed})
    }
    fn line(&self) -> String {
        format!(
            "{} · {:.1} s · peak RAM {:.0} MiB · peak disk {:.2} GB",
            if self.ok { "ok" } else { "failed" },
            self.seconds,
            self.self_peak.unwrap_or(self.child_peak) as f64 / (1 << 20) as f64,
            self.disk_peak as f64 / 1e9
        )
    }
}

fn dir_size(p: &Path) -> u64 {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| dir_size(&e.path()))
            .sum(),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// Run a converter, sampling disk use (every half second, or less often when
/// the walk is slow), optionally killing it.
fn measure(
    mut cmd: Command,
    watch: &[PathBuf],
    kill_after: Option<Duration>,
    log: &Path,
) -> Result<Run> {
    let log_file = fs::File::create(log)?;
    cmd.stdout(Stdio::null()).stderr(log_file);
    let stop = Arc::new(AtomicBool::new(false));
    let disk = Arc::new(AtomicU64::new(0));
    let sampler = {
        let (stop, disk, watch) = (stop.clone(), disk.clone(), watch.to_vec());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let used: u64 = watch.iter().map(|p| dir_size(p)).sum();
                disk.fetch_max(used, Ordering::Relaxed);
                // Walking tens of thousands of scratch files is itself disk
                // work: keep it under a tenth of the time.
                let pause = (t.elapsed() * 9).max(Duration::from_millis(500));
                let until = Instant::now() + pause;
                while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        })
    };
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    let mut killed = false;
    if let Some(after) = kill_after {
        while start.elapsed() < after {
            if child.try_wait()?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if child.try_wait()?.is_none() {
            child.kill()?;
            killed = true;
        }
    }
    let (ok, child_peak) = wait_peak(&mut child)?;
    let seconds = start.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    disk.fetch_max(watch.iter().map(|p| dir_size(p)).sum(), Ordering::Relaxed);
    let text = fs::read_to_string(log).unwrap_or_default();
    let self_peak = text
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("peak_rss_mib="))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|m| m << 20);
    Ok(Run {
        ok: ok && !killed,
        seconds,
        self_peak,
        child_peak,
        disk_peak: disk.load(Ordering::Relaxed),
        killed,
    })
}

/// Wait for the child and return (success, peak resident bytes).
fn wait_peak(child: &mut std::process::Child) -> Result<(bool, u64)> {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut i64) -> i32;
        }
        let mut status = 0i32;
        let mut usage = [0i64; 18];
        // SAFETY: usage is at least as large as struct rusage on 64-bit Unix.
        let r = unsafe { wait4(child.id() as i32, &mut status, 0, usage.as_mut_ptr()) };
        if r < 0 {
            // Already reaped by try_wait.
            return Ok((child.wait()?.success(), 0));
        }
        let rss = usage[4].max(0) as u64;
        let rss = if cfg!(target_os = "macos") {
            rss
        } else {
            rss * 1024
        };
        // Exited normally with status 0.
        Ok((status & 0x7f == 0 && (status >> 8) & 0xff == 0, rss))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let status = child.wait()?;
        let peak = crate::fast::win::memory_of(Some(child.as_raw_handle() as isize))
            .map_or(0, |m| m.peak_working_set_size as u64);
        Ok((status.success(), peak))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok((child.wait()?.success(), 0))
    }
}

/// SHA-256 with the LAS "generating software" field zeroed.
fn normhash(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 8 << 20];
    let mut pos = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for (i, b) in buf[..n].iter_mut().enumerate() {
            let at = pos + i as u64;
            if (58..90).contains(&at) {
                *b = 0;
            }
            if at >= 90 {
                break;
            }
        }
        h.update(&buf[..n]);
        pos += n as u64;
    }
    Ok(format!("{:x}", h.finalize()))
}

/// Independent structural check of a COPC file: LAS 1.4 header, point count,
/// the COPC info VLR, and every hierarchy page. Node byte ranges must lie
/// inside the file and node counts must add up to the header count.
pub fn validate(path: &Path, expected: u64) -> Value {
    match check_copc(path) {
        Ok((points, nodes, pages)) => json!({
            "ok": points == expected,
            "points": points,
            "expected": expected,
            "nodes": nodes,
            "hierarchy_pages": pages,
        }),
        Err(e) => json!({"ok": false, "error": e.to_string()}),
    }
}

fn check_copc(path: &Path) -> Result<(u64, u64, u64)> {
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut head = [0u8; 549];
    f.read_exact(&mut head)?;
    if &head[0..4] != b"LASF" || head[24] != 1 || head[25] != 4 {
        return Err("not a LAS 1.4 file".into());
    }
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let header_points = u64_at(&head, 247);
    if &head[377..382] != b"copc\0" || head[393..395] != [1, 0] {
        return Err("first VLR is not COPC info".into());
    }
    let (root, size) = (u64_at(&head, 469), u64_at(&head, 477));
    let mut stack = vec![(root, size)];
    let (mut points, mut nodes, mut pages) = (0u64, 0u64, 0u64);
    while let Some((offset, size)) = stack.pop() {
        if size % 32 != 0 || offset.checked_add(size).is_none_or(|e| e > len) {
            return Err(format!("hierarchy page out of range at {offset}").into());
        }
        pages += 1;
        let mut page = vec![0u8; size as usize];
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut page)?;
        for e in page.chunks_exact(32) {
            let off = u64_at(e, 16);
            let bytes = i32::from_le_bytes(e[24..28].try_into()?);
            let count = i32::from_le_bytes(e[28..32].try_into()?);
            if count == -1 {
                stack.push((off, bytes as u64));
            } else if count > 0 {
                if bytes <= 0 || off.checked_add(bytes as u64).is_none_or(|end| end > len) {
                    return Err(format!("node data out of range at {off}").into());
                }
                points += count as u64;
                nodes += 1;
            }
        }
    }
    if points != header_points {
        return Err(format!("hierarchy holds {points} points, header {header_points}").into());
    }
    Ok((points, nodes, pages))
}

fn machine(work: &Path) -> Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu": cpu_name(),
        "threads": std::thread::available_parallelism().map_or(0, usize::from),
        "ram_bytes": total_ram(),
        "disk_free_bytes": disk_free(work),
    })
}

fn cpu_name() -> String {
    #[cfg(target_os = "macos")]
    {
        sysctl_string("machdep.cpu.brand_string").unwrap_or_default()
    }
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("model name"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(|v| v.trim().to_owned())
            })
            .unwrap_or_default()
    }
    #[cfg(windows)]
    {
        std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        String::new()
    }
}

#[cfg(target_os = "macos")]
fn sysctl_raw(name: &str) -> Option<Vec<u8>> {
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const std::ffi::c_char,
            old: *mut u8,
            len: *mut usize,
            new: *const u8,
            newlen: usize,
        ) -> i32;
    }
    let c = std::ffi::CString::new(name).ok()?;
    let mut len = 0usize;
    // SAFETY: a null buffer asks for the length only.
    if unsafe {
        sysctlbyname(
            c.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null(),
            0,
        )
    } != 0
    {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: buf holds len bytes.
    if unsafe { sysctlbyname(c.as_ptr(), buf.as_mut_ptr(), &mut len, std::ptr::null(), 0) } != 0 {
        return None;
    }
    buf.truncate(len);
    Some(buf)
}
#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
    let b = sysctl_raw(name)?;
    Some(
        String::from_utf8_lossy(&b)
            .trim_end_matches('\0')
            .to_owned(),
    )
}

fn total_ram() -> u64 {
    #[cfg(target_os = "macos")]
    {
        sysctl_raw("hw.memsize")
            .and_then(|b| Some(u64::from_ne_bytes(b.get(..8)?.try_into().ok()?)))
            .unwrap_or(0)
    }
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("MemTotal:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            })
            .map_or(0, |kib| kib * 1024)
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct Status {
            length: u32,
            load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page: u64,
            avail_page: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_extended: u64,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(s: *mut Status) -> i32;
        }
        // SAFETY: zeroed is a valid bit pattern; length is set as the API requires.
        let mut s: Status = unsafe { std::mem::zeroed() };
        s.length = std::mem::size_of::<Status>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 {
            return 0;
        }
        s.total_phys
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        0
    }
}

fn disk_free(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        // POSIX df output: the fourth column of the last line is available KiB.
        Command::new("df")
            .arg("-Pk")
            .arg(path)
            .output()
            .ok()
            .and_then(|o| {
                let s = String::from_utf8_lossy(&o.stdout).into_owned();
                s.lines()
                    .last()?
                    .split_whitespace()
                    .nth(3)?
                    .parse::<u64>()
                    .ok()
            })
            .map_or(0, |kib| kib * 1024)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                dir: *const u16,
                avail: *mut u64,
                total: *mut u64,
                free: *mut u64,
            ) -> i32;
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: wide is NUL-terminated; the out pointers are valid.
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) } == 0 {
            return 0;
        }
        avail
    }
    #[cfg(not(any(unix, windows)))]
    {
        0
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn gb(v: &Value) -> String {
    v.as_u64()
        .map_or("–".into(), |b| format!("{:.2} GB", b as f64 / 1e9))
}
fn mib(v: &Value) -> String {
    v.as_u64().map_or("–".into(), |b| {
        format!("{:.0} MiB", b as f64 / (1 << 20) as f64)
    })
}
fn secs(v: &Value) -> String {
    v.as_f64().map_or("–".into(), |s| {
        if s >= 120.0 {
            format!("{:.0} min {:.0} s", (s / 60.0).floor(), s % 60.0)
        } else {
            format!("{s:.1} s")
        }
    })
}
fn yes(v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "–",
    }
}

/// One-page, dependency-free report. The JSON next to it holds every number.
fn html(r: &Value) -> String {
    let m = &r["machine"];
    let mut rows = String::new();
    let mut row = |name: &str, run: &Value| {
        if run.is_null() {
            return;
        }
        rows += &format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(name),
            secs(&run["seconds"]),
            mib(&run["peak_rss_bytes"]),
            gb(&run["disk_peak_bytes"]),
            gb(&run["output_bytes"]),
            if run["validation"]["ok"].as_bool() == Some(true) {
                "valid".to_owned()
            } else if run["validation"].is_null() {
                "–".to_owned()
            } else {
                format!(
                    "invalid: {}",
                    esc(run["validation"]["error"]
                        .as_str()
                        .unwrap_or("count mismatch"))
                )
            }
        );
    };
    row(
        &format!(
            "Nivora {} · --ram-mib {}",
            r["engine"].as_str().unwrap_or(""),
            r["ram_mib"]
        ),
        &r["nivora"],
    );
    row("untwine", &r["untwine"]);
    let resume = &r["resume"];
    let resume_html = if resume.is_null() {
        "<p>Kill and resume test not run.</p>".to_owned()
    } else {
        format!(
            "<p>Killed {} times, then resumed. Total {} · peak RAM {} · output identical to the clean run: <b>{}</b>.</p>",
            resume["kills"].as_array().map_or(0, |k| k.len()),
            secs(&resume["seconds_total"]),
            mib(&resume["peak_rss_bytes"]),
            yes(&resume["matches_clean_run"])
        )
    };
    let ceiling = format!(
        "<p class=big>Peak RAM {} with a {} MiB ceiling: <b>{}</b></p>",
        mib(&r["nivora"]["peak_rss_bytes"]),
        r["ram_mib"],
        if r["nivora"]["under_ceiling"].as_bool() == Some(true) {
            "within the ceiling"
        } else {
            "above the ceiling or not measured"
        }
    );
    format!(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Nivora bench report</title>
<style>body{{font:15px/1.5 system-ui,sans-serif;max-width:860px;margin:2rem auto;padding:0 1rem;color:#1d2430}}h1{{font-size:1.5rem}}table{{border-collapse:collapse;width:100%;margin:1rem 0}}td,th{{border-bottom:1px solid #d8dde6;padding:.45rem .5rem;text-align:right}}td:first-child,th:first-child{{text-align:left}}th{{font-weight:600;color:#4a5568}}.big{{font-size:1.15rem}}.muted{{color:#5b6576;font-size:.9rem}}code{{background:#f1f3f7;padding:0 .25rem;border-radius:3px}}</style></head><body>
<h1>Nivora bench report</h1>
<p class=muted>{os}/{arch} · {cpu} · {threads} threads · {ram:.1} GiB RAM · engine {engine}</p>
<p>Input: {points} points · {bytes}{rep}</p>
{ceiling}
<table><tr><th>Converter</th><th>Time</th><th>Peak RAM</th><th>Peak disk</th><th>COPC size</th><th>Check</th></tr>{rows}</table>
{resume_html}
<p class=muted>Peak RAM is the converter's peak resident memory. Peak disk includes temporary files and the output, sampled every 0.5 s. The check reads the LAS 1.4 header, the COPC info record and every hierarchy page, and requires node counts to sum to the input point count. All numbers are in <code>report.json</code>.</p>
</body></html>"#,
        os = esc(m["os"].as_str().unwrap_or("")),
        arch = esc(m["arch"].as_str().unwrap_or("")),
        cpu = esc(m["cpu"].as_str().unwrap_or("")),
        threads = m["threads"],
        ram = m["ram_bytes"].as_u64().unwrap_or(0) as f64 / GIB as f64,
        engine = esc(r["engine"].as_str().unwrap_or("")),
        points = r["input"]["points"],
        bytes = gb(&r["input"]["bytes"]),
        rep = if r["input"]["replicated"].as_bool() == Some(true) {
            format!(
                " · built from {} copies of {}",
                r["mosaic"]["copies"],
                esc(r["tile"]["path"].as_str().unwrap_or(""))
            )
        } else {
            String::new()
        },
    )
}

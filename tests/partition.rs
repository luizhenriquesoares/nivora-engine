//! The partition route must write the same bytes as the in-memory route,
//! including after a resumed run.
use las::{Builder, Color, Point, Writer, point::Format};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

fn source(path: &Path, n: u64) {
    let mut builder = Builder::from((1, 4));
    let mut format = Format::new(7).unwrap();
    format.is_compressed = true;
    builder.point_format = format;
    let mut w = Writer::from_path(path, builder.into_header().unwrap()).unwrap();
    let mut s = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    for i in 0..n {
        // Two dense clusters on a sparse slab, so the octree is uneven.
        let (x, y, z) = match i % 5 {
            0 => (next() * 400.0, next() * 300.0, next() * 4.0),
            1 | 2 => (30.0 + next() * 3.0, 40.0 + next() * 3.0, next() * 40.0),
            _ => (310.0 + next() * 9.0, 200.0 + next() * 2.0, next() * 9.0),
        };
        w.write_point(Point {
            x,
            y,
            z,
            intensity: i as u16,
            gps_time: Some(i as f64 * 0.001),
            color: Some(Color::new(i as u16, (i >> 3) as u16, (i >> 7) as u16)),
            ..Default::default()
        })
        .unwrap();
    }
    w.close().unwrap();
}

fn command(input: &Path, out: &Path, extra: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nivora"));
    c.arg("convert")
        .arg(input)
        .arg("-o")
        .arg(out)
        .arg("--wkt")
        .arg(input.with_extension("wkt"))
        .args(["--node-size", "600", "--threads", "3"])
        .args(extra)
        .env("NIVORA_PARTITION_POINTS", "5000")
        .env("NIVORA_POOL_BYTES", "200000");
    c
}

fn normalized(out: &Path) -> Vec<u8> {
    let mut bytes = fs::read(out).unwrap();
    bytes[58..90].fill(0);
    bytes
}

fn convert(input: &Path, out: &Path, extra: &[&str]) -> Vec<u8> {
    let status = command(input, out, extra).status().unwrap();
    assert!(status.success(), "{extra:?}");
    normalized(out)
}

/// Value of `name=` in the engine's log.
fn metric(log: &str, name: &str) -> u64 {
    log.split_whitespace()
        .find_map(|w| w.strip_prefix(name)?.strip_prefix('='))
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{name} missing from {log}"))
}

#[test]
fn partition_matches_memory_route() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.laz");
    source(&input, 260_000);
    fs::write(input.with_extension("wkt"), "LOCAL_CS[\"test\"]").unwrap();
    let memory = convert(&input, &dir.path().join("a.copc.laz"), &[]);
    let part = convert(&input, &dir.path().join("b.copc.laz"), &["--partition"]);
    assert!(memory == part, "partition route differs from memory route");
    let resumed = convert(
        &input,
        &dir.path().join("c.copc.laz"),
        &["--partition", "--resume", "--checkpoint-secs", "0"],
    );
    assert!(
        memory == resumed,
        "resumable route differs from memory route"
    );
    assert!(!dir.path().join("c.copc.laz.checkpoints").exists());
}

/// Every grid goes to the log after every batch and comes back when a point
/// needs it, with the input in no spatial order at all. The run is killed at
/// each of its first checkpoints, so states with grids in the log are resumed.
#[test]
fn grids_in_the_log_survive_kills() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.laz");
    source(&input, 520_000);
    fs::write(input.with_extension("wkt"), "LOCAL_CS[\"test\"]").unwrap();
    let memory = convert(&input, &dir.path().join("a.copc.laz"), &[]);

    let out = dir.path().join("b.copc.laz");
    let run = command(&input, &out, &["--partition"])
        .env("NIVORA_GRID_IDLE", "0")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{log}");
    assert!(metric(&log, "grids_stored") > 0 && metric(&log, "grids_loaded") > 0);
    assert!(
        memory == normalized(&out),
        "stored grids changed the output"
    );

    let out = dir.path().join("c.copc.laz");
    let resumable = || {
        let mut c = command(
            &input,
            &out,
            &["--partition", "--resume", "--checkpoint-secs", "0"],
        );
        // One block per batch: more checkpoints to be killed at.
        c.args(["--threads", "1"]);
        c.env("NIVORA_GRID_IDLE", "0");
        c
    };
    let mut first_pass_kills = 0;
    for _ in 0..8 {
        let mut child = resumable().stderr(Stdio::piped()).spawn().unwrap();
        let mut seen = String::new();
        for line in BufReader::new(child.stderr.take().unwrap()).lines() {
            seen = line.unwrap();
            assert!(!seen.contains("starting over"), "{seen}");
            if seen.starts_with("checkpoint ") {
                break;
            }
        }
        child.kill().unwrap();
        child.wait().unwrap();
        first_pass_kills += seen.starts_with("checkpoint blocks=") as u32;
    }
    assert!(first_pass_kills >= 2, "{first_pass_kills} first-pass kills");
    assert!(!out.exists());
    let run = resumable().output().unwrap();
    let log = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{log}");
    assert!(!log.contains("starting over"), "{log}");
    assert!(
        memory == normalized(&out),
        "a killed run changed the output"
    );
}

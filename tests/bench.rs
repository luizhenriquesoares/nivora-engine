//! The bench keeps checkpoints in its clean run and continues it with
//! `--resume` after an interruption.
use las::{Builder, Point, Writer, point::Format};
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn tile(path: &Path, n: u64) {
    let mut b = Builder::from((1, 4));
    let mut f = Format::new(6).unwrap();
    f.is_compressed = true;
    b.point_format = f;
    let mut w = Writer::from_path(path, b.into_header().unwrap()).unwrap();
    let mut s = 0x9e37_79b9_7f4a_7c15u64;
    for i in 0..n {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        w.write_point(Point {
            x: (s & 0xFFFF) as f64 * 0.01,
            y: (s >> 16 & 0xFFFF) as f64 * 0.01,
            z: (s >> 32 & 0x3FFF) as f64 * 0.01,
            gps_time: Some(i as f64),
            ..Default::default()
        })
        .unwrap();
    }
    w.close().unwrap();
}

fn bench(input: &Path, work: &Path, extra: &[&str]) -> Value {
    let run = Command::new(env!("CARGO_BIN_EXE_nivora"))
        .arg("bench")
        .arg(input)
        .args([
            "--size-gb",
            "0",
            "--ram-mib",
            "512",
            "--no-untwine",
            "--no-kill",
            "--yes",
        ])
        .arg("--work")
        .arg(work)
        .args(extra)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    serde_json::from_slice(&fs::read(work.join("report.json")).unwrap()).unwrap()
}

#[test]
fn clean_run_keeps_checkpoints_and_resumes() {
    let dir = std::env::temp_dir().join(format!("nivora-bench-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("tile.laz");
    tile(&input, 3_000_000);
    let work = dir.join("work");

    let fresh = bench(&input, &work, &[]);
    let clean = &fresh["nivora"];
    assert_eq!(clean["ok"], true);
    assert_eq!(clean["checkpoint_secs"], 30);
    assert!(clean.get("continued_after_interruption").is_none());
    assert!(!work.join("out.copc.laz.checkpoints").exists());

    // Interrupt a clean run the way the bench starts it, once it has written
    // a checkpoint: the bench continues it instead of starting over, and says
    // its time is not comparable.
    fs::create_dir_all(work.join("tmp")).unwrap();
    let cp = work.join("out.copc.laz.checkpoints");
    // Anything beside the manifest is saved work.
    let saved = || fs::read_dir(&cp).map_or(0, |d| d.count()) > 1;
    let mut child = Command::new(env!("CARGO_BIN_EXE_nivora"))
        .arg("convert")
        .arg(&input)
        .arg("-o")
        .arg(work.join("out.copc.laz"))
        .arg("--wkt")
        .arg(work.join("local.wkt"))
        .args(["--ram-mib", "512", "--spill-dir"])
        .arg(work.join("tmp"))
        .args(["--resume", "--checkpoint-secs", "0"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while !saved() && child.try_wait().unwrap().is_none() {
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(saved(), "conversion ended before its first checkpoint");
    let resumed = bench(&input, &work, &["--resume"]);
    let clean2 = &resumed["nivora"];
    assert_eq!(clean2["ok"], true);
    assert_eq!(clean2["continued_after_interruption"], true);
    assert_eq!(clean2["time_comparable"], false);
    assert_eq!(clean2["normalized_sha256"], clean["normalized_sha256"]);
    assert!(!work.join("out.copc.laz.checkpoints").exists());
    let _ = fs::remove_dir_all(&dir);
}

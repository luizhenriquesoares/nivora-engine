//! The partition route must write the same bytes as the in-memory route,
//! including after a resumed run.
use las::{Builder, Color, Point, Writer, point::Format};
use std::{fs, path::Path, process::Command};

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

fn convert(input: &Path, out: &Path, extra: &[&str]) -> Vec<u8> {
    let status = Command::new(env!("CARGO_BIN_EXE_nivora"))
        .arg("convert")
        .arg(input)
        .arg("-o")
        .arg(out)
        .arg("--wkt")
        .arg(input.with_extension("wkt"))
        .args(["--node-size", "600", "--threads", "3"])
        .args(extra)
        .env("NIVORA_PARTITION_POINTS", "5000")
        .env("NIVORA_POOL_BYTES", "200000")
        .status()
        .unwrap();
    assert!(status.success(), "{extra:?}");
    let mut bytes = fs::read(out).unwrap();
    bytes[58..90].fill(0);
    bytes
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

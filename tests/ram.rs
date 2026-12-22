//! `--ram-mib` is a ceiling: the partition route must finish under it with
//! the real buffer budgets (no test hooks) and write the same bytes for
//! every ceiling. Run in release mode; the input has three million points.
use las::{Builder, Color, Point, Writer, point::Format};
use std::{fs, path::Path, process::Command};

fn source(path: &Path, n: u64) {
    let mut builder = Builder::from((1, 4));
    let mut format = Format::new(7).unwrap();
    format.is_compressed = true;
    builder.point_format = format;
    let mut w = Writer::from_path(path, builder.into_header().unwrap()).unwrap();
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    for i in 0..n {
        // A dense facade, a street slab and scattered vegetation.
        let (x, y, z) = match i % 4 {
            0 | 1 => (next() * 80.0, 20.0 + next() * 0.3, next() * 25.0),
            2 => (next() * 80.0, next() * 40.0, next() * 0.2),
            _ => (next() * 80.0, next() * 40.0, next() * 12.0),
        };
        w.write_point(Point {
            x,
            y,
            z,
            intensity: i as u16,
            gps_time: Some(i as f64 * 0.0001),
            color: Some(Color::new(i as u16, (i >> 5) as u16, (i >> 9) as u16)),
            ..Default::default()
        })
        .unwrap();
    }
    w.close().unwrap();
}

/// Normalized output bytes and the peak resident size the engine reported.
fn convert(input: &Path, out: &Path, ram: u32, extra: &[&str]) -> (Vec<u8>, u64) {
    let run = Command::new(env!("CARGO_BIN_EXE_nivora"))
        .arg("convert")
        .arg(input)
        .arg("-o")
        .arg(out)
        .arg("--wkt")
        .arg(input.with_extension("wkt"))
        .args(["--partition", "--ram-mib", &ram.to_string()])
        .args(extra)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{log}");
    let peak = log
        .lines()
        .find_map(|l| l.strip_prefix("peak_rss_mib="))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut bytes = fs::read(out).unwrap();
    bytes[58..90].fill(0);
    (bytes, peak)
}

#[test]
fn partition_route_stays_under_ram_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.laz");
    source(&input, 3_000_000);
    fs::write(input.with_extension("wkt"), "LOCAL_CS[\"test\"]").unwrap();
    let mut first = None;
    for ram in [128u32, 256, 512, 1024] {
        let (bytes, peak) = convert(
            &input,
            &dir.path().join(format!("{ram}.copc.laz")),
            ram,
            &[],
        );
        // Zero only where the platform cannot report it.
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(peak > 0, "peak RSS not reported");
        }
        assert!(peak <= ram as u64, "peak {peak} MiB above --ram-mib {ram}");
        match &first {
            None => first = Some(bytes),
            Some(b) => assert!(*b == bytes, "output depends on --ram-mib"),
        }
    }
}

/// Checkpoints hold every partition and grid. Saving them as often as
/// allowed must keep the run under the ceiling and change no output byte.
#[test]
fn checkpoints_stay_under_ram_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.laz");
    source(&input, 3_000_000);
    fs::write(input.with_extension("wkt"), "LOCAL_CS[\"test\"]").unwrap();
    let (plain, _) = convert(&input, &dir.path().join("plain.copc.laz"), 512, &[]);
    for ram in [128u32, 512] {
        let (saved, peak) = convert(
            &input,
            &dir.path().join(format!("saved{ram}.copc.laz")),
            ram,
            &["--resume", "--checkpoint-secs", "0"],
        );
        assert!(peak <= ram as u64, "peak {peak} MiB above --ram-mib {ram}");
        assert!(plain == saved, "checkpoints changed the output");
    }
}

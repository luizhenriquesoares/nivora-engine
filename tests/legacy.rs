//! Legacy point formats 0-5 are rewritten as PF6/PF7 and keep every field.
use las::{Builder, Color, Point, Reader, Writer, point::Classification, point::Format};
use std::{path::Path, process::Command};

fn points(n: u64, format: u8) -> Vec<Point> {
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let f = Format::new(format).unwrap();
    (0..n)
        .map(|i| {
            let r = next();
            let returns = 1 + (r % 5) as u8;
            let class = [2u8, 5, 6, 9, 12, 17][(r >> 8) as usize % 6];
            Point {
                x: (r >> 12 & 0xFFFF) as f64 * 0.01,
                y: (r >> 28 & 0xFFFF) as f64 * 0.01,
                z: (r >> 44 & 0x3FFF) as f64 * 0.01,
                intensity: (r >> 3) as u16,
                return_number: 1 + (r >> 5) as u8 % returns,
                number_of_returns: returns,
                scan_direction: if r & 1 == 0 {
                    las::point::ScanDirection::LeftToRight
                } else {
                    las::point::ScanDirection::RightToLeft
                },
                is_edge_of_flight_line: r & 2 != 0,
                // Legacy class 12 is written by the las crate for overlap points.
                classification: Classification::new(if class == 12 { 1 } else { class }).unwrap(),
                is_overlap: class == 12,
                is_synthetic: r & 4 != 0,
                is_key_point: r & 8 != 0,
                is_withheld: r & 16 != 0,
                scan_angle: ((r >> 20) % 181) as f32 - 90.0,
                user_data: (r >> 40) as u8,
                point_source_id: (r >> 48) as u16,
                gps_time: f.has_gps_time.then_some(i as f64 * 0.25 + 1000.0),
                color: f
                    .has_color
                    .then(|| Color::new((r >> 7) as u16, (r >> 23) as u16, (r >> 39) as u16)),
                ..Default::default()
            }
        })
        .collect()
}

fn write(path: &Path, format: u8, version: (u8, u8), pts: &[Point]) {
    let mut b = Builder::from(version);
    let mut f = Format::new(format).unwrap();
    f.is_compressed = path.extension().unwrap() == "laz";
    b.point_format = f;
    let mut w = Writer::from_path(path, b.into_header().unwrap()).unwrap();
    for p in pts {
        w.write_point(p.clone()).unwrap();
    }
    w.close().unwrap();
}

/// Fields that must survive, in a form that sorts and compares exactly.
type Key = (
    (i64, i64, i64),
    u16,
    u8,
    u8,
    u8,
    u8,
    u16,
    u8,
    i32,
    u64,
    [u16; 3],
);
fn key(p: &Point) -> Key {
    let flags = p.is_synthetic as u8
        | (p.is_key_point as u8) << 1
        | (p.is_withheld as u8) << 2
        | (p.is_edge_of_flight_line as u8) << 3
        | (matches!(p.scan_direction, las::point::ScanDirection::LeftToRight) as u8) << 4
        | (p.is_overlap as u8) << 5;
    let c = p.color.unwrap_or_default();
    (
        (
            (p.x * 100.0).round() as i64,
            (p.y * 100.0).round() as i64,
            (p.z * 100.0).round() as i64,
        ),
        p.intensity,
        p.return_number,
        p.number_of_returns,
        u8::from(p.classification),
        flags,
        p.point_source_id,
        p.user_data,
        p.scan_angle.round() as i32,
        p.gps_time.unwrap_or(0.0).to_bits(),
        [c.red, c.green, c.blue],
    )
}

fn check(format: u8, version: (u8, u8), ext: &str) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join(format!("in.{ext}"));
    let pts = points(160_000, format);
    write(&input, format, version, &pts);
    let wkt = dir.path().join("crs.wkt");
    std::fs::write(&wkt, "LOCAL_CS[\"test\"]").unwrap();
    let out = dir.path().join("out.copc.laz");
    let run = Command::new(env!("CARGO_BIN_EXE_nivora"))
        .arg("convert")
        .arg(&input)
        .arg("--output")
        .arg(&out)
        .arg("--wkt")
        .arg(&wkt)
        .arg("--node-size")
        .arg("20000")
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "PF{format}: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let mut r = Reader::from_path(&out).unwrap();
    let target = if matches!(format, 2 | 3 | 5) { 7 } else { 6 };
    assert_eq!(r.header().point_format().to_u8().unwrap(), target);
    let mut got: Vec<Point> = r.read_all().unwrap().points().map(|p| p.unwrap()).collect();
    assert_eq!(got.len(), pts.len(), "PF{format}: point count");
    let mut want: Vec<_> = pts.iter().map(key).collect();
    let mut have: Vec<_> = got.drain(..).map(|p| key(&p)).collect();
    want.sort_unstable();
    have.sort_unstable();
    assert!(want == have, "PF{format}: attributes differ");
    // The staged copy is gone after success.
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".pf"))
        .collect();
    assert!(left.is_empty(), "staged files left: {left:?}");
}

#[test]
fn pf1_laz_12() {
    check(1, (1, 2), "laz");
}

#[test]
fn pf3_laz_12() {
    check(3, (1, 2), "laz");
}

#[test]
fn pf0_las_10() {
    check(0, (1, 0), "las");
}

#[test]
fn pf2_laz_13() {
    check(2, (1, 3), "laz");
}

#[test]
fn pf1_laz_14() {
    check(1, (1, 4), "laz");
}

#[test]
fn legacy_routes_agree() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.laz");
    write(&input, 3, (1, 2), &points(260_000, 3));
    let wkt = dir.path().join("crs.wkt");
    std::fs::write(&wkt, "LOCAL_CS[\"test\"]").unwrap();
    let run = |name: &str, extra: &[&str]| {
        let out = dir.path().join(name);
        let r = Command::new(env!("CARGO_BIN_EXE_nivora"))
            .arg("convert")
            .arg(&input)
            .arg("--output")
            .arg(&out)
            .arg("--wkt")
            .arg(&wkt)
            .args(extra)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        std::fs::read(out).unwrap()
    };
    let memory = run("a.copc.laz", &[]);
    let resumed = run(
        "b.copc.laz",
        &[
            "--partition",
            "--resume",
            "--checkpoint-secs",
            "0",
            "--ram-mib",
            "512",
        ],
    );
    assert!(
        memory == resumed,
        "partition route differs on a legacy input"
    );
}

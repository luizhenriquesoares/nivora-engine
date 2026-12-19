//! Write a synthetic LAS 1.4 PF7 LAZ tile for smoke tests and CI:
//! a dense facade, a street slab and scattered vegetation.
//! Usage: fixture OUTPUT.laz POINTS
use las::{Builder, Color, Point, Writer, point::Format};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 3 {
        return Err("fixture OUTPUT.laz POINTS".into());
    }
    let n: u64 = a[2].parse()?;
    let mut builder = Builder::from((1, 4));
    let mut format = Format::new(7)?;
    format.is_compressed = true;
    builder.point_format = format;
    let mut w = Writer::from_path(&a[1], builder.into_header()?)?;
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    for i in 0..n {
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
            return_number: 1,
            number_of_returns: 1,
            gps_time: Some(i as f64 * 0.0001),
            color: Some(Color::new(i as u16, (i >> 5) as u16, (i >> 9) as u16)),
            ..Default::default()
        })?;
    }
    w.close()?;
    Ok(())
}

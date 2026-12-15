#![allow(dead_code)]
#[path = "../vendor/laz/src/models.rs"]
mod models;
mod codec {
    include!("../vendor/laz/src/decoders.rs");
    #[test]
    fn exact_intervals() {
        for size in [2, 8, 9, 16, 17, 33, 64, 128, 256, 516, 2048] {
            for mode in 0..4 {
                let mut model = models::ArithmeticModel::new(size as u32, false, &[]);
                if mode == 1 {
                    model.update_cycle = size as u32;
                    model.symbol_count.fill(2);
                    model.update();
                } else if mode >= 2 {
                    model.symbol_count[if mode == 3 { 0 } else { size / 3 }] += 8000;
                    model.update_cycle = 8000;
                    model.update();
                }
                let mut d = ArithmeticDecoder::new(std::io::repeat(0));
                for len in [0x01007fffu32, 0xffffffff] {
                    let unit = len >> 15;
                    for q in 0..=(len - 1) / unit {
                        d.value = q * unit;
                        d.length = len;
                        let expected = model.distribution.partition_point(|&b| b <= q) - 1;
                        model.symbols_until_update = 2;
                        let actual = d.decode_symbol(&mut model).unwrap();
                        assert_eq!(actual as usize, expected, "alphabet {size}, quotient {q}");
                    }
                }
            }
        }
    }
}

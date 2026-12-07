//! SDK-free regressions from independently verified synthetic BC blocks.
//! Exercises both the gated WD1 fix path (`decode_with_fix(..., true)`) and
//! the default-OFF stock path (`decode_with_fix(..., false)`).

use super::*;

struct Case {
    name: &'static str,
    packed: &'static str,
    size: usize,
    hash: u64,
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn golden_groups() -> [&'static [Case]; 7] {
    [
        include!("bcpack_goldens/bc1.rs"),
        include!("bcpack_goldens/bc2.rs"),
        include!("bcpack_goldens/bc3.rs"),
        include!("bcpack_goldens/bc4.rs"),
        include!("bcpack_goldens/bc5.rs"),
        include!("bcpack_goldens/bc6.rs"),
        include!("bcpack_goldens/bc7.rs"),
    ]
}

#[test]
fn independent_synthetic_goldens() {
    let tables = Tables::builtin().unwrap();
    let mut count = 0;
    for (bc, cases) in (1u8..=7).zip(golden_groups()) {
        for case in cases {
            let packed = hex(case.packed);
            let mut guarded = vec![0xa5; case.size + 32];
            let output = &mut guarded[16..16 + case.size];
            decode_with_fix(bc, &packed, output, &tables, true).expect(case.name);
            assert_eq!(fnv(output), case.hash, "{}", case.name);
            assert!(
                guarded[..16]
                    .iter()
                    .chain(&guarded[16 + case.size..])
                    .all(|&b| b == 0xa5)
            );
            if case.name.ends_with("-request") {
                for cut in [0, 1, packed.len() / 2] {
                    assert!(
                        decode_with_fix(
                            bc,
                            &packed[..cut],
                            &mut guarded[16..16 + case.size],
                            &tables,
                            true,
                        )
                        .is_err(),
                        "{} truncated at {cut}",
                        case.name
                    );
                }
                let mut padded = packed.clone();
                padded.extend([0; 8]);
                decode_with_fix(bc, &padded, &mut guarded[16..16 + case.size], &tables, true)
                    .unwrap();
                assert_eq!(fnv(&guarded[16..16 + case.size]), case.hash);
                padded.push(0xff);
                assert!(
                    decode_with_fix(
                        bc,
                        &padded,
                        &mut guarded[16..16 + case.size],
                        &tables,
                        true,
                    )
                    .is_err()
                );
            }
            count += 1;
        }
    }
    assert_eq!(count, 1076);
}

#[test]
fn independent_synthetic_goldens_stock_vs_fixed_gate() {
    let tables = Tables::builtin().unwrap();
    let mut stock_exact_total = 0usize;
    let mut fixed_exact_total = 0usize;
    for (bc, cases) in (1u8..=7).zip(golden_groups()) {
        let mut stock_exact = 0usize;
        for case in cases {
            let packed = hex(case.packed);
            let mut out_stock = vec![0u8; case.size];
            let res_stock = decode_with_fix(bc, &packed, &mut out_stock, &tables, false);
            if bc == 2 {
                assert_eq!(
                    res_stock,
                    Err(Error("unsupported BC format")),
                    "stock must gate BC2 off: {}",
                    case.name
                );
            } else if res_stock.is_ok() && fnv(&out_stock) == case.hash {
                stock_exact += 1;
            }

            let mut out_fixed = vec![0u8; case.size];
            decode_with_fix(bc, &packed, &mut out_fixed, &tables, true).expect(case.name);
            assert_eq!(fnv(&out_fixed), case.hash, "{}", case.name);
            fixed_exact_total += 1;
        }
        match bc {
            2 => assert_eq!(stock_exact, 0),
            1 | 4 => {
                // Stock scheduler lacks per-lane output budget and omitted flush zeros,
                // failing 25 of 49 unpaired 12-lane cases (24 exact / 25 rejected).
                assert_eq!(stock_exact, 24, "BC{bc} stock exact count");
            }
            3 | 5 | 6 | 7 => assert_eq!(stock_exact, cases.len(), "BC{bc} stock parity"),
            _ => unreachable!(),
        }
        stock_exact_total += stock_exact;
    }
    assert_eq!(stock_exact_total, 977);
    assert_eq!(fixed_exact_total, 1076);
}

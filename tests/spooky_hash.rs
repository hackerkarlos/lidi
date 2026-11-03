//! Guards the vendored `fasthash-sys` patch: the Spooky hash lidi puts on the
//! wire must be identical on x86_64 and aarch64.

use fasthash::HasherExt;
use std::hash::Hasher;

const EXPECTED: u128 = 50_963_162_579_153_047_729_177_790_727_913_809_875;

#[test]
fn spooky_128_is_architecture_independent() {
    let mut hasher = fasthash::SpookyHasherExt::default();
    hasher.write(b"lidi spooky hash fixture: the quick brown fox jumps over the lazy dog");
    assert_eq!(hasher.finish_ext(), EXPECTED);
}

/// Computed on amd64 (docker `--platform linux/amd64`).
const EXPECTED_LONG: u128 = 23_256_580_035_087_347_893_101_214_092_554_582_776;

const LONG_LEN: u32 = 4196;
const LONG_WRITES: [usize; 4] = [1, 63, 192, 1_000];

/// 4 196 bytes: longer than SpookyHash's 192-byte block, so the long path runs.
fn long_input() -> Vec<u8> {
    (0..LONG_LEN)
        .map(|i| (i.wrapping_mul(31).wrapping_add(7) % 251) as u8)
        .collect()
}

fn hash_split(input: &[u8]) -> u128 {
    let mut hasher = fasthash::SpookyHasherExt::default();
    let mut rest = input;
    for len in LONG_WRITES {
        let (head, tail) = rest.split_at(len);
        hasher.write(head);
        rest = tail;
    }
    hasher.write(rest);
    hasher.finish_ext()
}

#[test]
fn spooky_128_long_path_with_split_writes_is_architecture_independent() {
    assert_eq!(hash_split(&long_input()), EXPECTED_LONG);
}

#[test]
fn spooky_128_single_write_equals_split_writes() {
    let input = long_input();
    let mut hasher = fasthash::SpookyHasherExt::default();
    hasher.write(&input);
    assert_eq!(hasher.finish_ext(), hash_split(&input));
}

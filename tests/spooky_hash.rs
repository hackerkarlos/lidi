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

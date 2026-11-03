# Vendored fasthash-sys

- Upstream: crates.io `fasthash-sys` **0.3.2** (unmodified C/C++ sources, `Cargo.toml`, `src/macos/`).
- Licence: Apache-2.0 (`Cargo.toml`). `LICENSE` is the upstream text from
  github.com/flier/rust-fasthash (the crates.io package omits it); upstream has no NOTICE file.
- Why: `fasthash` 0.4.0 depends on `fasthash-sys` with default features
  (`sse42`, `aes`, `avx`, `avx2`) and offers no way to turn them off, so
  `-msse4.2 -maes -mavx -mavx2` reached clang on arm64 and the build failed.
  Wired in through `[patch.crates-io]` in the root `Cargo.toml`.
- Only two files differ from upstream (`.cargo-ok`, cargo's download marker, was dropped):
  1. `build.rs` — SIMD flags/sources are only used when `CARGO_CFG_TARGET_ARCH == "x86_64"`.
  2. `src/linux/fasthash.rs` — pre-generated binding uses `i8` instead of
     `::std::os::raw::c_char` (`c_char` is `u8` on aarch64 Linux, but `fasthash`
     casts to `*const i8`). Identical on x86_64.
- Hash output is unchanged: `tests/spooky_hash.rs` asserts one fixed Spooky-128
  value, the same on x86_64 and aarch64.

## Diff vs upstream

```diff
--- a/build.rs	2026-11-02 16:21:23
+++ b/build.rs	2026-11-02 16:21:23
@@ -49,6 +49,8 @@
 }
 
 fn main() {
+    // Vendored change: the SIMD code and -m flags only exist on x86_64.
+    let x86_64 = env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "x86_64");
     let mut gcc_config = gcc::Build::new();
 
     gcc_config
@@ -71,26 +73,26 @@
         .file("src/t1ha/src/t1ha1.c")
         .file("src/t1ha/src/t1ha2.c");
 
-    if cfg!(feature = "sse42") {
+    if x86_64 && cfg!(feature = "sse42") {
         gcc_config
             .flag("-msse4.2")
             .file("src/smhasher/metrohash64crc.cpp")
             .file("src/smhasher/metrohash128crc.cpp");
     }
 
-    if cfg!(feature = "aes") {
+    if x86_64 && cfg!(feature = "aes") {
         gcc_config
             .define("T1HA0_AESNI_AVAILABLE", Some("1"))
             .flag("-maes")
             .file("src/t1ha/src/t1ha0_ia32aes_noavx.c");
 
-        if cfg!(feature = "avx") {
+        if x86_64 && cfg!(feature = "avx") {
             gcc_config
                 .flag("-mavx")
                 .file("src/t1ha/src/t1ha0_ia32aes_avx.c");
         }
 
-        if cfg!(feature = "avx2") {
+        if x86_64 && cfg!(feature = "avx2") {
             gcc_config
                 .flag("-mavx2")
                 .file("src/t1ha/src/t1ha0_ia32aes_avx2.c");
--- a/src/linux/fasthash.rs	2026-11-02 16:28:12
+++ b/src/linux/fasthash.rs	2026-11-02 16:28:12
@@ -21,19 +21,19 @@
 extern "C" {
     #[link_name = "\u{1}_Z18CityHash32WithSeedPKcmj"]
     pub fn CityHash32WithSeed(
-        buf: *const ::std::os::raw::c_char,
+        buf: *const i8,
         len: usize,
         seed: uint32,
     ) -> uint32;
 }
 extern "C" {
     #[link_name = "\u{1}_Z10CityHash64PKcm"]
-    pub fn CityHash64(buf: *const ::std::os::raw::c_char, len: usize) -> uint64;
+    pub fn CityHash64(buf: *const i8, len: usize) -> uint64;
 }
 extern "C" {
     #[link_name = "\u{1}_Z18CityHash64WithSeedPKcmm"]
     pub fn CityHash64WithSeed(
-        buf: *const ::std::os::raw::c_char,
+        buf: *const i8,
         len: usize,
         seed: uint64,
     ) -> uint64;
@@ -41,7 +41,7 @@
 extern "C" {
     #[link_name = "\u{1}_Z19CityHash64WithSeedsPKcmmm"]
     pub fn CityHash64WithSeeds(
-        buf: *const ::std::os::raw::c_char,
+        buf: *const i8,
         len: usize,
         seed0: uint64,
         seed1: uint64,
@@ -49,31 +49,31 @@
 }
 extern "C" {
     #[link_name = "\u{1}_Z11CityHash128PKcm"]
-    pub fn CityHash128(s: *const ::std::os::raw::c_char, len: usize) -> uint128;
+    pub fn CityHash128(s: *const i8, len: usize) -> uint128;
 }
 extern "C" {
     #[link_name = "\u{1}_Z19CityHash128WithSeedPKcmSt4pairImmE"]
     pub fn CityHash128WithSeed(
-        s: *const ::std::os::raw::c_char,
+        s: *const i8,
         len: usize,
         seed: uint128,
     ) -> uint128;
 }
 extern "C" {
     #[link_name = "\u{1}_Z14CityHashCrc128PKcm"]
-    pub fn CityHashCrc128(s: *const ::std::os::raw::c_char, len: usize) -> uint128;
+    pub fn CityHashCrc128(s: *const i8, len: usize) -> uint128;
 }
 extern "C" {
     #[link_name = "\u{1}_Z22CityHashCrc128WithSeedPKcmSt4pairImmE"]
     pub fn CityHashCrc128WithSeed(
-        s: *const ::std::os::raw::c_char,
+        s: *const i8,
         len: usize,
         seed: uint128,
     ) -> uint128;
 }
 extern "C" {
     #[link_name = "\u{1}_Z14CityHashCrc256PKcmPm"]
-    pub fn CityHashCrc256(s: *const ::std::os::raw::c_char, len: usize, result: *mut uint64);
+    pub fn CityHashCrc256(s: *const i8, len: usize, result: *mut uint64);
 }
 #[repr(C)]
 #[derive(Debug, Copy, Clone)]
@@ -115,46 +115,46 @@
     );
 }
 extern "C" {
-    pub fn farmhash(s: *const ::std::os::raw::c_char, len: usize) -> usize;
+    pub fn farmhash(s: *const i8, len: usize) -> usize;
 }
 extern "C" {
-    pub fn farmhash32(s: *const ::std::os::raw::c_char, len: usize) -> u32;
+    pub fn farmhash32(s: *const i8, len: usize) -> u32;
 }
 extern "C" {
-    pub fn farmhash32_with_seed(s: *const ::std::os::raw::c_char, len: usize, seed: u32) -> u32;
+    pub fn farmhash32_with_seed(s: *const i8, len: usize, seed: u32) -> u32;
 }
 extern "C" {
-    pub fn farmhash64(s: *const ::std::os::raw::c_char, len: usize) -> u64;
+    pub fn farmhash64(s: *const i8, len: usize) -> u64;
 }
 extern "C" {
-    pub fn farmhash64_with_seed(s: *const ::std::os::raw::c_char, len: usize, seed: u64) -> u64;
+    pub fn farmhash64_with_seed(s: *const i8, len: usize, seed: u64) -> u64;
 }
 extern "C" {
     pub fn farmhash64_with_seeds(
-        s: *const ::std::os::raw::c_char,
+        s: *const i8,
         len: usize,
         seed0: u64,
         seed1: u64,
     ) -> u64;
 }
 extern "C" {
-    pub fn farmhash128(s: *const ::std::os::raw::c_char, len: usize) -> uint128_c_t;
+    pub fn farmhash128(s: *const i8, len: usize) -> uint128_c_t;
 }
 extern "C" {
     pub fn farmhash128_with_seed(
-        s: *const ::std::os::raw::c_char,
+        s: *const i8,
         len: usize,
         seed: uint128_c_t,
     ) -> uint128_c_t;
 }
 extern "C" {
-    pub fn farmhash_fingerprint32(s: *const ::std::os::raw::c_char, len: usize) -> u32;
+    pub fn farmhash_fingerprint32(s: *const i8, len: usize) -> u32;
 }
 extern "C" {
-    pub fn farmhash_fingerprint64(s: *const ::std::os::raw::c_char, len: usize) -> u64;
+    pub fn farmhash_fingerprint64(s: *const i8, len: usize) -> u64;
 }
 extern "C" {
-    pub fn farmhash_fingerprint128(s: *const ::std::os::raw::c_char, len: usize) -> uint128_c_t;
+    pub fn farmhash_fingerprint128(s: *const i8, len: usize) -> uint128_c_t;
 }
 extern "C" {
     #[link_name = "\u{1}_Z13metrohash64_1PKhmjPh"]
```

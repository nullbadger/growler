//! What the macros refuse, and how they say it.
//!
//! The expected output is compared as text. It is recorded on Unix, with the
//! pinned toolchain; the behavior tests in `macros.rs` run everywhere.

#![cfg(all(feature = "macros", not(windows)))]

#[test]
fn unsupported_declarations_fail_compilation() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/*.rs");
}

//! Attribute errors that are reported before the generated code needs `growler`.
//! Everything else the macros refuse is tested in `growler/tests/compile_fail.rs`.

#![cfg(not(windows))]

#[test]
fn attribute_errors_fail_compilation() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/*.rs");
}

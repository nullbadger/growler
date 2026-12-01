#[test]
fn attribute_errors_fail_compilation() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/*.rs");
}

#[test]
fn smoke() {
    assert_eq!(mpluscode_core::VERSION, env!("CARGO_PKG_VERSION"));
}

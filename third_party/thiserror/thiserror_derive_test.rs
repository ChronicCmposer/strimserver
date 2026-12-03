// End-to-end guard for the thiserror derive path: #[derive(Error)] expands
// through the vendored thiserror-impl proc-macro (@thiserror_impl) and the
// resulting impls link against the thiserror facade rlib.

use thiserror::Error;

#[derive(Debug, Error)]
enum TestError {
    #[error("invalid value: {value}")]
    Invalid { value: u32 },
    #[error("wrapped: {0}")]
    Wrapped(#[from] std::io::Error),
}

#[test]
fn derive_error_display_uses_format_args() {
    let err = TestError::Invalid { value: 7 };
    assert_eq!(err.to_string(), "invalid value: 7");
}

#[test]
fn derive_error_from_wraps_source() {
    let io = std::io::Error::new(std::io::ErrorKind::Other, "boom");
    let err: TestError = io.into();
    assert!(err.to_string().contains("boom"));
}

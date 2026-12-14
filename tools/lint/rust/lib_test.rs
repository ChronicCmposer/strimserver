use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use no_comments_lib::{run, scan};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_path(tag: &str) -> PathBuf {
    let base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    base.join(format!("no_comments_{}_{}_{}", std::process::id(), tag, id))
}

fn write_file(tag: &str, contents: &[u8]) -> PathBuf {
    let path = temp_path(tag);
    std::fs::write(&path, contents).unwrap();
    path
}

fn as_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn position(source: &str) -> Option<(usize, usize)> {
    scan(source).map(|comment| (comment.line, comment.column))
}

fn verdict_args(file: &Path, log: &Path, exit: &Path, name: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "--log".to_string(),
        as_arg(log),
        "--exit-code".to_string(),
        as_arg(exit),
    ];
    if let Some(name) = name {
        args.push("--name".to_string());
        args.push(name.to_string());
    }
    args.push(as_arg(file));
    args
}

#[test]
fn scan_clean_returns_none() {
    assert_eq!(position("fn main() {}\n"), None);
}

#[test]
fn scan_line_comment_at_start() {
    assert_eq!(position("// hi\n"), Some((1, 1)));
}

#[test]
fn scan_suffix_comment() {
    assert_eq!(position("let x = 1; // note\n"), Some((1, 12)));
}

#[test]
fn scan_comment_only_file() {
    assert_eq!(position("// only\n"), Some((1, 1)));
}

#[test]
fn scan_outer_doc_comment() {
    assert_eq!(position("///\n"), Some((1, 1)));
}

#[test]
fn scan_inner_doc_comment() {
    assert_eq!(position("//!\n"), Some((1, 1)));
}

#[test]
fn scan_block_comment() {
    assert_eq!(position("/* */"), Some((1, 1)));
}

#[test]
fn scan_nested_block_comment() {
    assert_eq!(position("/* /* */ */"), Some((1, 1)));
}

#[test]
fn scan_outer_doc_block_comment() {
    assert_eq!(position("/** */"), Some((1, 1)));
}

#[test]
fn scan_inner_doc_block_comment() {
    assert_eq!(position("/*! */"), Some((1, 1)));
}

#[test]
fn scan_unterminated_block_comment() {
    assert_eq!(position("/* abc"), Some((1, 1)));
}

#[test]
fn scan_multiline_position() {
    assert_eq!(position("let a = 1;\nlet b = 2; /* x */\n"), Some((2, 12)));
}

#[test]
fn scan_column_counts_scalar_values() {
    assert_eq!(position("let s = \"\u{e9}\"; // x\n"), Some((1, 14)));
}

#[test]
fn scan_ignores_url_in_string() {
    assert_eq!(position("let u = \"rtmp://host\";\n"), None);
}

#[test]
fn scan_ignores_raw_string() {
    assert_eq!(position("let s = r#\"a // b\"#;\n"), None);
}

#[test]
fn scan_ignores_raw_byte_string() {
    assert_eq!(position("let s = br#\"a // b\"#;\n"), None);
}

#[test]
fn scan_ignores_c_string() {
    assert_eq!(position("let s = c\"a // b\";\n"), None);
}

#[test]
fn scan_ignores_raw_c_string() {
    assert_eq!(position("let s = cr#\"a // b\"#;\n"), None);
}

#[test]
fn scan_ignores_char_literal() {
    assert_eq!(position("let c = '/';\n"), None);
}

#[test]
fn scan_ignores_lifetime() {
    assert_eq!(position("fn f<'a>(x: &'a u8) -> &'a u8 { x }\n"), None);
}

#[test]
fn scan_allows_doc_attribute() {
    assert_eq!(position("#[doc = \"some docs\"]\nfn f() {}\n"), None);
}

#[test]
fn scan_ignores_block_marker_in_string() {
    assert_eq!(position("let s = \"/* not a comment */\";\n"), None);
}

#[test]
fn scan_returns_first_of_multiple_comments() {
    assert_eq!(position("// a\n// b\n"), Some((1, 1)));
}

#[test]
fn scan_ignores_byte_string() {
    assert_eq!(position("let s = b\"a // b\";\n"), None);
}

#[test]
fn scan_ignores_multi_hash_raw_string() {
    assert_eq!(position("let s = r##\"a // b\"##;\n"), None);
}

#[test]
fn scan_handles_crlf_positions() {
    assert_eq!(position("let a = 1;\r\n// x\r\n"), Some((2, 1)));
}

#[test]
fn run_check_clean_returns_zero() {
    let path = write_file("clean", b"fn main() {}\n");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&[as_arg(&path)], &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(out.is_empty());
    assert!(err.is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn run_check_comment_returns_one() {
    let path = write_file("comment", b"// x\n");
    let display = as_arg(&path);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&[display.clone()], &mut out, &mut err);
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{display}:1:1: comments are not allowed\n")
    );
    assert!(err.is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn run_check_missing_file_returns_two() {
    let path = temp_path("missing");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&[as_arg(&path)], &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
}

#[test]
fn run_check_unknown_flag_returns_two() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&["--bogus".to_string()], &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
}

#[test]
fn run_check_single_dash_flag_returns_two() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&["-x".to_string()], &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
}

#[test]
fn run_check_name_override() {
    let path = write_file("named", b"// x\n");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(
        &["--name".to_string(), "display.rs".to_string(), as_arg(&path)],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "display.rs:1:1: comments are not allowed\n"
    );
    assert!(err.is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn run_check_non_utf8_returns_two() {
    let path = write_file("binary", &[0xff, 0xfe, 0x00]);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&[as_arg(&path)], &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn run_verdict_clean_writes_zero() {
    let file = write_file("vclean", b"fn main() {}\n");
    let log = temp_path("vclean_log");
    let exit = temp_path("vclean_exit");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&verdict_args(&file, &log, &exit, None), &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(out.is_empty());
    assert!(err.is_empty());
    assert_eq!(std::fs::read_to_string(&exit).unwrap(), "0\n");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&exit);
}

#[test]
fn run_verdict_comment_writes_one() {
    let file = write_file("vcomment", b"// x\n");
    let log = temp_path("vcomment_log");
    let exit = temp_path("vcomment_exit");
    let display = as_arg(&file);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&verdict_args(&file, &log, &exit, None), &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(out.is_empty());
    assert!(err.is_empty());
    assert_eq!(std::fs::read_to_string(&exit).unwrap(), "1\n");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!("{display}:1:1: comments are not allowed\n")
    );
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&exit);
}

#[test]
fn run_verdict_read_error_writes_two() {
    let file = temp_path("vmissing");
    let log = temp_path("vmissing_log");
    let exit = temp_path("vmissing_exit");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&verdict_args(&file, &log, &exit, None), &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(out.is_empty());
    assert!(err.is_empty());
    assert_eq!(std::fs::read_to_string(&exit).unwrap(), "2\n");
    assert!(!std::fs::read_to_string(&log).unwrap().is_empty());
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&exit);
}

#[test]
fn run_verdict_name_override() {
    let file = write_file("vnamed", b"// x\n");
    let log = temp_path("vnamed_log");
    let exit = temp_path("vnamed_exit");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(
        &verdict_args(&file, &log, &exit, Some("lib.rs")),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert_eq!(std::fs::read_to_string(&exit).unwrap(), "1\n");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "lib.rs:1:1: comments are not allowed\n"
    );
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&exit);
}

#[test]
fn run_verdict_log_without_exit_returns_two() {
    let file = write_file("vhalf", b"fn main() {}\n");
    let log = temp_path("vhalf_log");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(
        &[
            "--log".to_string(),
            as_arg(&log),
            as_arg(&file),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&log);
}

#[test]
fn run_verdict_exit_without_log_returns_two() {
    let file = write_file("vhalf2", b"fn main() {}\n");
    let exit = temp_path("vhalf2_exit");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(
        &[
            "--exit-code".to_string(),
            as_arg(&exit),
            as_arg(&file),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&exit);
}

#[test]
fn run_verdict_write_failure_returns_two() {
    let file = write_file("vwrite", b"fn main() {}\n");
    let log = temp_path("vwrite_log");
    let exit = temp_path("vwrite_dir").join("nested").join("exit");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&verdict_args(&file, &log, &exit, None), &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(!err.is_empty());
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&log);
}

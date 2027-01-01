use strimserver_cli::{COMMIT, VERSION, run};

#[test]
fn version_prints_exact_format() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&["--version".to_owned()], &mut out, &mut err);
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("strimserver-cli {VERSION} ({COMMIT})\n")
    );
    assert!(err.is_empty());
}

#[test]
fn help_prints_usage() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&["--help".to_owned()], &mut out, &mut err);
    assert_eq!(code, 0);
    let output = String::from_utf8(out).unwrap();
    assert!(output.contains("usage: strimserver-cli"));
    assert!(output.contains("https://strim.cmposer.cc:4000"));
    assert!(output.contains("STRIMSERVER_PKI_DIR"));
    assert!(output.contains("client.crt"));
    assert!(output.contains("client.key"));
    assert!(output.contains("ca.crt"));
    assert!(err.is_empty());
}

#[test]
fn unknown_argument_prints_usage_to_stderr_and_exits_2() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&["--nope".to_owned()], &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    let error = String::from_utf8(err).unwrap();
    assert!(error.contains("usage: strimserver-cli"));
    assert!(error.contains("--nope"));
}

#[test]
fn extra_arguments_exit_2() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&["--help".to_owned(), "--version".to_owned()], &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert!(String::from_utf8(err).unwrap().contains("usage: strimserver-cli"));
}

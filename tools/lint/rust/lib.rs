use std::io::Write;

use ra_ap_rustc_lexer::{tokenize, TokenKind};

pub const USAGE: &str = "usage:
  no_comments <file>
  no_comments --log <path> --exit-code <path> [--name <display>] <file>
";

pub struct Comment {
    pub line: usize,
    pub column: usize,
}

pub fn scan(source: &str) -> Option<Comment> {
    let mut offset = 0usize;
    for token in tokenize(source) {
        let is_comment = matches!(
            token.kind,
            TokenKind::LineComment { .. } | TokenKind::BlockComment { .. }
        );
        if is_comment {
            return Some(locate(source, offset));
        }
        offset += token.len as usize;
    }
    None
}

fn locate(source: &str, offset: usize) -> Comment {
    let prefix = &source[..offset];
    let line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = prefix[line_start..].chars().count() + 1;
    Comment { line, column }
}

struct Options {
    log: Option<String>,
    exit_code: Option<String>,
    name: Option<String>,
    file: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Options, ()> {
    let mut log = None;
    let mut exit_code = None;
    let mut name = None;
    let mut file = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--log" => {
                index += 1;
                log = Some(args.get(index).ok_or(())?.clone());
            }
            "--exit-code" => {
                index += 1;
                exit_code = Some(args.get(index).ok_or(())?.clone());
            }
            "--name" => {
                index += 1;
                name = Some(args.get(index).ok_or(())?.clone());
            }
            _ if arg.starts_with('-') => return Err(()),
            _ => {
                if file.is_some() {
                    return Err(());
                }
                file = Some(arg.clone());
            }
        }
        index += 1;
    }
    if log.is_some() != exit_code.is_some() {
        return Err(());
    }
    if file.is_none() {
        return Err(());
    }
    Ok(Options {
        log,
        exit_code,
        name,
        file,
    })
}

pub fn run(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(()) => {
            let _ = stderr.write_all(USAGE.as_bytes());
            return 2;
        }
    };
    let file = options.file.as_deref().unwrap();
    let display = options.name.as_deref().unwrap_or(file);
    match (&options.log, &options.exit_code) {
        (None, None) => run_check(file, display, stdout, stderr),
        (Some(log), Some(exit)) => run_verdict(file, display, log, exit, stdout, stderr),
        _ => {
            let _ = stderr.write_all(USAGE.as_bytes());
            2
        }
    }
}

fn run_check(
    file: &str,
    display: &str,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let source = match std::fs::read_to_string(file) {
        Ok(source) => source,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return 2;
        }
    };
    match scan(&source) {
        Some(comment) => {
            let _ = writeln!(
                stdout,
                "{display}:{}:{}: comments are not allowed",
                comment.line, comment.column
            );
            1
        }
        None => 0,
    }
}

fn run_verdict(
    file: &str,
    display: &str,
    log_path: &str,
    exit_path: &str,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let _ = stdout;
    let (log_body, code) = match std::fs::read_to_string(file) {
        Ok(source) => match scan(&source) {
            Some(comment) => (
                format!(
                    "{display}:{}:{}: comments are not allowed\n",
                    comment.line, comment.column
                ),
                1,
            ),
            None => (String::new(), 0),
        },
        Err(error) => (format!("{error}\n"), 2),
    };
    let exit_body = format!("{code}\n");
    let mut failed = false;
    if let Err(error) = std::fs::write(log_path, log_body) {
        let _ = writeln!(stderr, "{error}");
        failed = true;
    }
    if let Err(error) = std::fs::write(exit_path, exit_body) {
        let _ = writeln!(stderr, "{error}");
        failed = true;
    }
    if failed { 2 } else { 0 }
}

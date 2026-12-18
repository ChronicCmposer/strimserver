    use super::*;

    fn pairs(contents: &str) -> Vec<(String, String)> {
        parse_env_file(contents).unwrap()
    }

    #[test]
    fn skips_comments_and_blanks() {
        let parsed = pairs("# comment\n\n  \nKEY=value\n");
        assert_eq!(parsed, vec![("KEY".into(), "value".into())]);
    }

    #[test]
    fn strips_export_and_quotes() {
        let parsed = pairs("export FOO=\"bar baz\"\nQUX='single'\n");
        assert_eq!(
            parsed,
            vec![
                ("FOO".into(), "bar baz".into()),
                ("QUX".into(), "single".into())
            ]
        );
    }

    #[test]
    fn joins_backslash_continuations() {
        let parsed = pairs("FOO=\"one\\\ntwo\"\n");
        assert_eq!(parsed, vec![("FOO".into(), "onetwo".into())]);
    }

    #[test]
    fn reports_malformed_line_number_without_value() {
        let error = parse_env_file("OK=1\nNOPE\n").unwrap_err();
        assert_eq!(error.line(), Some(2));
        assert!(!format!("{error}").contains("NOPE"));
    }

    #[test]
    fn rejects_unterminated_quote() {
        assert!(parse_env_file("FOO=\"oops\n").is_err());
    }

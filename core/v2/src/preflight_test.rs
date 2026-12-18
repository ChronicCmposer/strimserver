    use super::*;

    #[test]
    fn auth_codes_are_recognized() {
        for code in [
            "UnauthorizedOperation",
            "AccessDenied",
            "AuthFailure",
            "InvalidClientTokenId",
            "SignatureDoesNotMatch",
            "ExpiredToken",
            "UnrecognizedClientException",
            "AuthorizationError",
        ] {
            assert!(is_auth_code(code), "{code}");
        }
        assert!(!is_auth_code("ServiceUnavailable"));
        assert!(!is_auth_code("DryRunOperation"));
    }

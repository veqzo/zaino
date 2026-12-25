use serde_json::json;
use zaino_config::{
    ExpandedText, ExpansionMode, SecretError, SecretMap, SecretSource, expand_json_value,
    expand_str, is_valid_var_name, scan_var_names,
};

#[test]
fn validates_var_names_and_redacts_secret_map_debug() {
    assert!(is_valid_var_name("API_KEY"));
    assert!(is_valid_var_name("_PRIVATE_2"));
    assert!(!is_valid_var_name(""));
    assert!(!is_valid_var_name("1ABC"));
    assert!(!is_valid_var_name("FOO-BAR"));
    assert!(!is_valid_var_name("FOO.BAR"));

    let mut secrets = SecretMap::new();
    secrets.insert_env("TOKEN".to_owned(), "super-sensitive-token".to_owned());
    let debug_output = format!("{secrets:?}");
    assert!(debug_output.contains("TOKEN"));
    assert!(!debug_output.contains("super-sensitive-token"));
}

#[test]
fn handles_passthrough_substitution_escaping_and_non_recursive_values() {
    let mut secrets = SecretMap::new();
    secrets.insert_env("TOKEN".to_owned(), "actual-secret".to_owned());
    secrets.insert_env("NESTED".to_owned(), "${DO_NOT_EXPAND}".to_owned());

    // PassThrough preserves ${TOKEN} while validating presence and unescaping $${VAR}.
    let pass = expand_str(
        "Bearer ${TOKEN} $${MISSING_LITERAL} ${not-a-var} {harness}",
        &secrets,
        ExpansionMode::PassThrough,
    )
    .expect("passthrough with present var");
    assert_eq!(
        pass,
        ExpandedText {
            text: "Bearer ${TOKEN} ${MISSING_LITERAL} ${not-a-var} {harness}".to_owned(),
            substituted: false,
        }
    );

    // Substitute replaces ${TOKEN} with value without recursively expanding ${DO_NOT_EXPAND}.
    let sub = expand_str(
        "tok=${TOKEN}; nested=${NESTED}; lit=$${TOKEN}",
        &secrets,
        ExpansionMode::Substitute,
    )
    .expect("substitute with present vars");
    assert_eq!(
        sub,
        ExpandedText {
            text: "tok=actual-secret; nested=${DO_NOT_EXPAND}; lit=${TOKEN}".to_owned(),
            substituted: true,
        }
    );
    let expanded_debug = format!("{sub:?}");
    assert!(expanded_debug.contains("text_len"));
    assert!(!expanded_debug.contains("actual-secret"));

    // Escaped-only string reports substituted = false.
    let escaped_only = expand_str("$${UNSET_VAR}", &secrets, ExpansionMode::Substitute)
        .expect("escaped var does not require lookup");
    assert_eq!(
        escaped_only,
        ExpandedText {
            text: "${UNSET_VAR}".to_owned(),
            substituted: false,
        }
    );
}

#[test]
fn reports_missing_variables_in_both_modes_and_in_json_values() {
    let secrets = SecretMap::new();

    let err_pass = expand_str(
        "${MISSING_A} $${IGNORED} ${MISSING_B} ${MISSING_A}",
        &secrets,
        ExpansionMode::PassThrough,
    )
    .expect_err("missing var must fail even in passthrough");
    assert_eq!(
        err_pass,
        SecretError::MissingVars {
            names: vec!["MISSING_A".to_owned(), "MISSING_B".to_owned()],
        }
    );

    let err_json = expand_json_value(
        &json!({
            "nested": ["ok", "${ALPHA}", { "deep": "${BETA}" }],
            "count": 3,
            "flag": true
        }),
        &secrets,
        ExpansionMode::Substitute,
    )
    .expect_err("missing vars in json must fail");
    assert_eq!(
        err_json,
        SecretError::MissingVars {
            names: vec!["ALPHA".to_owned(), "BETA".to_owned()],
        }
    );
}

#[test]
fn resolves_process_env_case_insensitively_only_when_configured_while_dotenv_stays_exact() {
    let mut win_map = SecretMap::with_case_insensitive_env(true);
    win_map.insert_env("Path".to_owned(), "C:\\Windows\\System32".to_owned());
    win_map.insert_env("SHARED_KEY".to_owned(), "from-process-env".to_owned());
    win_map.insert_dotenv("MixedDotenv".to_owned(), "dotenv-val".to_owned());
    win_map.insert_dotenv("SHARED_KEY".to_owned(), "from-dotenv".to_owned());

    // Process env resolves case-insensitively on Windows.
    assert_eq!(
        win_map.get_with_source("PATH"),
        Some(("C:\\Windows\\System32", SecretSource::ProcessEnv))
    );
    assert_eq!(
        win_map.get_with_source("shared_key"),
        Some(("from-process-env", SecretSource::ProcessEnv))
    );
    assert!(!win_map.is_dotenv_only("SHARED_KEY"));

    // `.env` stays case-sensitive and is flagged as dotenv-only.
    assert_eq!(
        win_map.get_with_source("MixedDotenv"),
        Some(("dotenv-val", SecretSource::Dotenv))
    );
    assert!(win_map.is_dotenv_only("MixedDotenv"));
    assert_eq!(win_map.get_with_source("MIXEDDOTENV"), None);

    let win_dbg = format!("{win_map:?}");
    assert!(win_dbg.contains("SHARED_KEY"));
    assert!(win_dbg.contains("MixedDotenv"));
    assert!(!win_dbg.contains("from-process-env"));
    assert!(!win_dbg.contains("dotenv-val"));

    let expanded_win = expand_str(
        "${PATH}:${MixedDotenv}",
        &win_map,
        ExpansionMode::Substitute,
    )
    .expect("expand windows vars");
    assert_eq!(expanded_win.text, "C:\\Windows\\System32:dotenv-val");

    let missing_dotenv_case = expand_str("${MIXEDDOTENV}", &win_map, ExpansionMode::Substitute)
        .expect_err("wrong case in dotenv must fail");
    assert_eq!(
        missing_dotenv_case,
        SecretError::MissingVars {
            names: vec!["MIXEDDOTENV".to_owned()],
        }
    );

    // Unix mode keeps both process env and .env exact.
    let mut unix_map = SecretMap::with_case_insensitive_env(false);
    unix_map.insert_env("Path".to_owned(), "/usr/bin".to_owned());
    assert_eq!(
        unix_map.get_with_source("Path"),
        Some(("/usr/bin", SecretSource::ProcessEnv))
    );
    assert_eq!(unix_map.get_with_source("PATH"), None);
    let unix_err = expand_str("${PATH}", &unix_map, ExpansionMode::Substitute)
        .expect_err("wrong case in unix env must fail");
    assert_eq!(
        unix_err,
        SecretError::MissingVars {
            names: vec!["PATH".to_owned()],
        }
    );

    // scan_var_names deduplicates in order and skips escapes and invalid names.
    assert_eq!(
        scan_var_names("a=${FIRST} b=$${ESCAPED} c=${SECOND} d=${FIRST} e=${bad-name}"),
        vec!["FIRST".to_owned(), "SECOND".to_owned()]
    );
}

#[test]
fn detects_secret_like_values_and_skips_existing_var_refs_and_normal_settings() {
    assert!(
        zaino_config::detect_secret_value("github", Some("GITHUB_TOKEN"), "ghp_fake000000000000")
            .is_some()
    );
    assert!(
        zaino_config::detect_secret_value("openai", Some("KEY"), "sk-fake00000000000000").is_some()
    );
    assert!(
        zaino_config::detect_secret_value("api", Some("Authorization"), "Bearer fake_tok_0000")
            .is_some()
    );
    assert!(
        zaino_config::detect_secret_value(
            "db",
            Some("URL"),
            "https://user:opaquepass@db.example.com"
        )
        .is_some()
    );

    assert!(
        zaino_config::detect_secret_value("github", Some("GITHUB_TOKEN"), "${GITHUB_TOKEN}")
            .is_none()
    );
    assert!(zaino_config::detect_secret_value("claude", Some("model"), "sonnet").is_none());
    assert!(
        zaino_config::detect_secret_value("mcp", Some("url"), "https://mcp.example.com/sse")
            .is_none()
    );

    assert_eq!(
        zaino_config::replace_secret_with_var("Bearer fake_tok_0000", "API_AUTH"),
        "Bearer ${API_AUTH}"
    );
    assert_eq!(
        zaino_config::replace_secret_with_var("ghp_fake000000000000", "GITHUB_TOKEN"),
        "${GITHUB_TOKEN}"
    );
}

#[test]
fn detects_partial_var_bypass_and_embedded_or_new_secret_shapes() {
    // Secret alongside a ${VAR} reference must still be detected.
    assert!(
        zaino_config::detect_secret_value("db", Some("URL"), "https://admin:s3cr3t@${DB_HOST}/app")
            .is_some()
    );
    assert!(
        zaino_config::detect_secret_value("github", None, "ghp_real_0123456789abcd_${ENV}")
            .is_some()
    );
    assert!(
        zaino_config::detect_secret_value(
            "github",
            Some("GITHUB_TOKEN"),
            "ghp_real_0123456789abcd_${ENV}"
        )
        .is_some()
    );

    // Pure var references in secret positions must still be skipped.
    assert!(
        zaino_config::detect_secret_value("api", Some("Authorization"), "Bearer ${API_TOKEN}")
            .is_none()
    );
    assert!(
        zaino_config::detect_secret_value(
            "db",
            Some("URL"),
            "https://${DB_USER}:${DB_PASS}@db.example.com/app"
        )
        .is_none()
    );
    assert!(
        zaino_config::detect_secret_value(
            "hook",
            None,
            "curl -H \"Authorization: Bearer ${API_TOKEN}\" https://example.com"
        )
        .is_none()
    );

    // Embedded prefixes in hook commands/args.
    assert!(
        zaino_config::detect_secret_value("hook", None, "--token=ghp_fake000000000000").is_some()
    );
    assert!(
        zaino_config::detect_secret_value(
            "hook",
            None,
            "curl -H \"Authorization: Bearer sk-fake00000000000000\" https://example.com"
        )
        .is_some()
    );

    // Hyphenated key names.
    assert!(
        zaino_config::detect_secret_value("mcp", Some("X-Api-Key"), "opaque-fake-key-value")
            .is_some()
    );
    assert!(
        zaino_config::detect_secret_value("mcp", Some("api-key"), "opaque-fake-key-value")
            .is_some()
    );

    // AWS ASIA, Stripe rk_live_, JWT eyJ...
    assert!(zaino_config::detect_secret_value("aws", None, "ASIA0000000000000000").is_some());
    assert!(zaino_config::detect_secret_value("stripe", None, "rk_live_fake00000000").is_some());
    assert!(
        zaino_config::detect_secret_value(
            "jwt",
            None,
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.fake_sig"
        )
        .is_some()
    );
}

#[test]
fn avoids_false_positives_on_pat_and_auth_substrings() {
    assert!(
        zaino_config::detect_secret_value("env", Some("PATH"), "/usr/local/bin:/usr/bin").is_none()
    );
    assert!(
        zaino_config::detect_secret_value("hook", Some("outputPattern"), "error: .*").is_none()
    );
    assert!(zaino_config::detect_secret_value("meta", Some("author"), "alice").is_none());
}

#[test]
fn detects_url_query_params_and_extended_prefixes() {
    // (a) URL query parameters
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://mcp.example.com/sse?api_key=opaque_secret_123"
        )
        .is_some()
    );
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://mcp.example.com/sse?foo=sk_live_fake00000000"
        )
        .is_some()
    );
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://mcp.example.com/sse?api_key=${MY_API_KEY}"
        )
        .is_none()
    );
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://mcp.example.com/sse?page=2&sort=asc"
        )
        .is_none()
    );

    // (c) Extended prefix list
    for sample in [
        "sk_live_fake00000000",
        "sk_test_fake00000000",
        "tvly-fake00000000000",
        "fc-fake0000000000000",
        "pplx-fake00000000000",
        "gsk_fake000000000000",
        "lin_api_fake00000000",
        "ntn_fake000000000000",
        "sbp_fake000000000000",
        "ya29.fake00000000000",
        "SG.fake0000000000000",
        "xapp-fake00000000000",
        "ATATTfake00000000000",
        "glpat-fake0000000000",
    ] {
        assert!(
            zaino_config::detect_secret_value("mcp", None, sample).is_some(),
            "expected prefix sample `{sample}` to be detected"
        );
    }
}

#[test]
fn detects_extended_secret_key_names_without_false_positives() {
    for key in [
        "PGPASSWORD",
        "APITOKEN",
        "CLIENTSECRET",
        "PASS",
        "COOKIE",
        "SESSION",
        "PASSPHRASE",
        "DSN",
    ] {
        assert!(
            zaino_config::detect_secret_value("cfg", Some(key), "opaque-value").is_some(),
            "expected key `{key}` to be treated as secret"
        );
    }

    for key in ["STRIPE_KEY", "CUSTOM_KEY"] {
        assert!(zaino_config::detect_secret_value("cfg", Some(key), "opaque-value").is_none());
    }
    assert!(
        zaino_config::detect_secret_value("env", Some("PATH"), "/usr/local/bin:/usr/bin").is_none()
    );
    assert!(
        zaino_config::detect_secret_value("hook", Some("outputPattern"), "error: .*").is_none()
    );
    assert!(zaino_config::detect_secret_value("meta", Some("author"), "alice").is_none());
}

#[test]
fn redact_secret_preview_never_exposes_tail_or_arbitrary_head() {
    let short = zaino_config::redact_secret_preview("short_secret");
    assert!(short.starts_with("***"), "short: {short}");
    assert!(short.contains("12"), "short: {short}");
    assert!(!short.contains("shor") && !short.contains("cret"));

    let prefixed = zaino_config::redact_secret_preview("ghp_fake0000000000001234");
    assert!(prefixed.starts_with("ghp_"), "prefixed: {prefixed}");
    assert!(prefixed.contains("24"), "prefixed: {prefixed}");
    assert!(!prefixed.contains("1234") && !prefixed.contains("0000"));

    let unprefixed = zaino_config::redact_secret_preview("opaque_very_long_secret_1234");
    assert!(unprefixed.starts_with("***"), "unprefixed: {unprefixed}");
    assert!(unprefixed.contains("28"), "unprefixed: {unprefixed}");
    assert!(!unprefixed.contains("opaq") && !unprefixed.contains("1234"));
}

#[test]
fn detects_nested_url_query_fragment_and_userinfo_without_false_positives() {
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://app.example/cb?next=https://idp.example/x?access_token=opaque1234567890"
        )
        .is_some(),
        "nested query access_token must be detected"
    );
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://app.example/cb#access_token=opaque1234567890&token_type=bearer"
        )
        .is_some(),
        "fragment access_token must be detected"
    );
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://a.example/?u=https://user:opaquepass@b.example/"
        )
        .is_some(),
        "nested URL userinfo must be detected"
    );
    assert!(
        zaino_config::detect_secret_value(
            "mcp",
            Some("url"),
            "https://a.example/?next=https://b.example/?page=2"
        )
        .is_none(),
        "benign nested URL lookalike must not be detected"
    );
}

#[test]
fn secret_scan_handles_multibyte_char_at_auth_scheme_length() {
    // `·` spans bytes 6..8, so a naive split at `"Bearer ".len()` (7) would panic.
    assert!(zaino_config::detect_secret_value("skill", None, "abcdef·ghij").is_none());
}

#[test]
fn auth_and_url_placeholders_survive_tokenization() {
    for (sample, shell_refs) in [
        ("Bearer \u{24}{TOKEN:-placeholder 123456789}", false),
        (
            "https://example.com/?token=\u{24}{TOKEN:-fallback 123456789 & password=not-a-value}",
            false,
        ),
        ("https://example.com/?token={{ TOKEN or fallback }}", false),
        (
            r#"curl "https://example.com/?token=$(cat /run/secrets/api)""#,
            true,
        ),
    ] {
        assert!(
            zaino_config::secret_pattern_spans(sample, shell_refs).is_empty(),
            "unexpected candidate for reference: {sample}"
        );
    }

    let url = "https://example.com/?token=\u{24}{TOKEN:-safe fallback}&password=longer1234";
    let found = zaino_config::secret_pattern_spans(url, false);
    assert_eq!(found.len(), 1);
    assert_eq!(&url[found[0].clone()], "longer1234");
}

#[test]
fn secret_scan_ignores_regex_doc_patterns_and_keeps_real_keys() {
    assert!(!zaino_config::is_secret_value_pattern(
        "sk-[A-Za-z0-9]{20,}"
    ));
    assert!(!zaino_config::is_secret_value_pattern(
        "Match `sk-[A-Za-z0-9]{20,}` or `AKIA[0-9A-Z]{16}` in docs."
    ));
    assert!(!zaino_config::is_secret_value_pattern(
        "AKIA[0-9A-Za-z]{16}"
    ));
    assert!(zaino_config::is_secret_value_pattern(
        "sk-aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd" // secret-scan:allow
    ));
    assert!(zaino_config::is_secret_value_pattern(
        "AKIAIOSFODNN7EXAMPLE" // secret-scan:allow
    ));
}

#[test]
fn secret_scan_detects_known_prefix_keys_with_trailing_chars_and_ignores_regexes() {
    assert!(zaino_config::is_secret_value_pattern(
        "*sk-aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd*" // secret-scan:allow
    ));
    assert!(zaino_config::is_secret_value_pattern(
        "Did you set sk-proj-aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd?" // secret-scan:allow
    ));
    assert!(zaino_config::is_secret_value_pattern(
        "**ghp_0123456789abcdef0123456789abcdef0123**" // secret-scan:allow
    ));
    assert!(zaino_config::is_secret_value_pattern(
        r#"{"aws":"AKIAIOSFODNN7EXAMPLE\n"}"# // secret-scan:allow
    ));
    assert!(zaino_config::is_secret_value_pattern(
        "xoxb-1234567890-1234567890*" // secret-scan:allow
    ));
    assert!(zaino_config::is_secret_value_pattern(
        "sk-aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd[0]" // secret-scan:allow
    ));
    assert!(!zaino_config::is_secret_value_pattern(
        "sk-[A-Za-z0-9]{20,}"
    ));
    assert!(!zaino_config::is_secret_value_pattern("AKIA[0-9A-Z]{16}"));
}
#[test]
fn repeated_markers_have_monotone_and_linear_scan_work() {
    for copies in [256, 512] {
        let repeated = format!(
            "{}\n{}\n{}",
            "a://".repeat(copies),
            "Bearer ${EXAMPLE_TOKEN} ".repeat(copies),
            "Basic example ".repeat(copies),
        );
        let mut last = None;
        let mut inspected = 0;
        let spans = zaino_config::scan_secret_patterns(&repeated, true, |cursor, bytes| {
            assert!(last.is_none_or(|previous| previous < cursor));
            last = Some(cursor);
            inspected += bytes;
        });
        assert_eq!(spans, [] as [std::ops::Range<usize>; 0]);
        assert_eq!(last, Some(repeated.len() - 1));
        assert!(
            inspected <= 3 * repeated.len(),
            "inspected {inspected} bytes for a {}-byte input",
            repeated.len()
        );
    }
}

#[test]
fn search_by_value_depends_on_the_length_of_the_value() {
    // (name, value, text, redacted text)
    let cases = [
        ("DB_PIN", "4821", "login 4821", "login [redacted]"),
        ("DB_PIN", "4821", "port 48210", "port 48210"),
        ("DB_PIN", "4821", "a4821 4821_ é4821", "a4821 4821_ é4821"),
        ("DB_PIN", "4821", "'4821', 4821", "'[redacted]', [redacted]"),
        (
            "API_TOKEN",
            "synthetic-value",
            "xsynthetic-valuex",
            "x[redacted]x",
        ),
        ("COREPACK_ENABLE_AUTO_PIN", "0", "port 8080", "port 8080"),
        ("DB_PIN", "80", "port 8080 80", "port 8080 80"),
        ("DB_PIN", "s3cr3t", "-p s3cr3t", "-p [redacted]"),
        // Characters count, not bytes.
        ("DB_PIN", "äöü", "is äöü", "is äöü"),
        ("DB_PIN", "äöüß", "is äöüß", "is [redacted]"),
        ("DB_PIN", "ééééééé", "xééééééé", "xééééééé"),
        ("DB_PIN", "éééééééé", "xéééééééé", "x[redacted]"),
        // A rejected match must not hide a later one that overlaps it.
        ("DB_PIN", "a-a-a", "xa-a-a-a", "xa-[redacted]"),
        // Each line follows the rule for its own length.
        (
            "DB_PIN",
            "synthetic-long-line\r\nwxyz\nab",
            "xsynthetic-long-linex wxyz wxyzq ab",
            "x[redacted]x [redacted] wxyzq ab",
        ),
    ];
    for (name, value, text, redacted) in cases {
        let mut process = SecretMap::new();
        process.insert_env(name.to_owned(), value.to_owned());
        let mut dotenv = SecretMap::new();
        dotenv.insert_dotenv(name.to_owned(), value.to_owned());
        let hidden = text != redacted;
        for secrets in [process, dotenv] {
            assert_eq!(secrets.redact_approval(text), redacted, "{name}: {text}");
            assert_eq!(
                secrets.contains_private_value_line_in(text),
                hidden,
                "{name}: {text}"
            );
            assert_eq!(
                secrets.contains_value_line_in(text),
                hidden,
                "{name}: {text}"
            );
        }
    }
}

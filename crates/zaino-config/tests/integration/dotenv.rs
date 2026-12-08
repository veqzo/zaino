use std::collections::BTreeMap;

use zaino_config::{DotenvError, parse_dotenv};

#[test]
fn parses_comments_export_quotes_escapes_and_rejects_shell_expansion() {
    let input = concat!(
        "\u{feff}# leading comment\n",
        "\n",
        "   # indented comment\n",
        "export API_KEY = super-secret # inline comment after space\n",
        "HASH_IN_VAL=abc#def\n",
        "SINGLE='literal $HOME ${OTHER} \\n'\n",
        "DOUBLE=\"line1\\nline2\\t\\\"quoted\\\"\\\\${NOT_EXPANDED}\" # trailing note\n",
        "EMPTY=\n",
        "EMPTY_COMMENT= # empty value\n",
        "exported=still_a_key\n",
        "API_KEY=overwritten\n",
    );

    let parsed = parse_dotenv(input).expect("parse valid .env");
    let expected = BTreeMap::from([
        ("API_KEY".to_owned(), "overwritten".to_owned()),
        (
            "DOUBLE".to_owned(),
            "line1\nline2\t\"quoted\"\\${NOT_EXPANDED}".to_owned(),
        ),
        ("EMPTY".to_owned(), String::new()),
        ("EMPTY_COMMENT".to_owned(), String::new()),
        ("HASH_IN_VAL".to_owned(), "abc#def".to_owned()),
        ("SINGLE".to_owned(), "literal $HOME ${OTHER} \\n".to_owned()),
        ("exported".to_owned(), "still_a_key".to_owned()),
    ]);
    assert_eq!(parsed, expected);
}

#[test]
fn rejects_invalid_dotenv_lines_without_exposing_secret_values() {
    let missing_eq = parse_dotenv("ONLY_A_KEY\n").expect_err("missing equals must fail");
    assert_eq!(missing_eq, DotenvError::MissingEquals { line: 1 });

    let bad_key = parse_dotenv("123_BAD=top-secret-value\n").expect_err("invalid key must fail");
    assert_eq!(bad_key, DotenvError::InvalidKey { line: 1 });
    assert!(!bad_key.to_string().contains("top-secret-value"));

    let unterminated_single = parse_dotenv("SAMPLE_KEY='never-closed\n")
        .expect_err("unterminated single quote must fail");
    assert_eq!(
        unterminated_single,
        DotenvError::UnterminatedQuote {
            line: 1,
            quote: '\'',
        }
    );
    assert!(!unterminated_single.to_string().contains("never-closed"));

    let unterminated_double = parse_dotenv("SAMPLE_KEY=\"never-closed\\\n")
        .expect_err("unterminated double quote must fail");
    assert_eq!(
        unterminated_double,
        DotenvError::UnterminatedQuote {
            line: 1,
            quote: '"',
        }
    );

    let bad_escape =
        parse_dotenv("SAMPLE_KEY=\"bad\\xsecret\"\n").expect_err("invalid escape must fail");
    assert_eq!(
        bad_escape,
        DotenvError::InvalidEscape {
            line: 1,
            escape: 'x',
        }
    );
    assert!(!bad_escape.to_string().contains("bad"));

    let trailing =
        parse_dotenv("SAMPLE_KEY=\"ok\" junk\n").expect_err("trailing characters must fail");
    assert_eq!(trailing, DotenvError::TrailingCharacters { line: 1 });
    assert!(!trailing.to_string().contains("junk"));
}

use std::path::Path;
use std::time::{Duration, Instant};

use super::{sanitize_markdown_secrets, sanitize_support_file_secrets};
use crate::{ImportError, ImportReport, SecretCandidate, SecretDecision, SecretPrompter};

struct Replace;

impl SecretPrompter for Replace {
    fn confirm_secret(&mut self, _: &SecretCandidate) -> Result<SecretDecision, ImportError> {
        Ok(SecretDecision::ReplaceWithVar("VAR".into()))
    }
}

fn synthetic_case_source(source: &str) -> String {
    let replacements: &[(&str, &[&str])] = &[
        ("@GHP@", &["ghp_", "aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3z5A"]),
        (
            "@GITHUB_PAT@",
            &[
                "github_",
                "pat_",
                "11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            ],
        ),
        (
            "@ANTHROPIC@",
            &[
                "sk-ant-",
                "api03-",
                "Zx9fake0Qw8fake7Er6fake5Ty4fake3Ui2fake1",
            ],
        ),
        (
            "@SLACK@",
            &[
                "xoxb-",
                "123456789012-1234567890123-AbCdEfGhIjKlMnOpQrStUvWx",
            ],
        ),
        ("@AWS@", &["AKIA", "Z7QW3RTY5UIO9PAS"]),
        ("@GOOGLE@", &["AIza", "SyD-fake0123456789abcdefghijklmnop"]),
        (
            "@JWT@",
            &[
                "eyJ",
                "hbGciOiJIUzI1NiJ9.",
                "eyJ",
                "zdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJlZmFrZQ",
            ],
        ),
        (
            "@MASKED_GHP@",
            &["ghp_", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"],
        ),
    ];
    let mut rendered = source.to_owned();
    for (marker, parts) in replacements {
        if rendered.contains(marker) {
            rendered = rendered.replace(marker, &parts.concat());
        }
    }
    rendered
}

const CASES: &[(&str, &str, bool, &str)] = &[
    ("B001", "rule.md", true, "api_key: abc123def456 and more"),
    ("B002", "rule.md", true, "password: letmein."),
    ("B003", "rule.md", false, "password: descriptive slug"),
    ("B004", "rule.md", false, "key = descriptive slug"),
    (
        "B005",
        "rule.md",
        false,
        "Colors: one entry per extracted color. Key = descriptive slug (`oxblood-deep`, `editorial-magenta`, not `blue-800`).",
    ),
    ("B006", "rule.md", false, "Token: required"),
    ("B007", "rule.md", false, "Session: persistent"),
    ("B008", "rule.md", false, "Credentials: optional."),
    ("B009", "rule.md", false, "- `password`: string"),
    (
        "B010",
        "agents/security-reviewer.md",
        false,
        "- Passwords: argon2/bcrypt, constant-time comparison for tokens, no user enumeration in login errors.",
    ),
    (
        "B011",
        "rule.md",
        false,
        "- Password: argon2/bcrypt, constant-time comparison.",
    ),
    ("B012", "rule.md", true, "password: hunter22"),
    (
        "B013",
        "rule.md",
        true,
        "Use `password: hunter22` in tests.",
    ),
    ("B014", "rule.md", true, "password: `hunter22`"),
    ("B015", "rule.md", true, "**Password**: hunter22"),
    ("B016", "rule.md", false, "Password: see the vault entry"),
    (
        "B017",
        "rule.md",
        false,
        "password: hunter22 or ask the admin",
    ),
    ("B018", "rule.md", true, "DB_PASSWORD=hunter22 npm start"),
    (
        "B019",
        "rule.md",
        true,
        "DB_PASSWORD=correcthorse (rotate monthly)",
    ),
    ("B020", "rule.md", false, "api_key = two words here"),
    ("B021", "rule.md", true, "token = 'quoted two word secret'"),
    (
        "B022",
        "rule.md",
        false,
        "Password: 'tis the season, don't share it",
    ),
    ("B023", "rule.md", false, "## Token: required"),
    ("B024", "rule.md", false, "hotkey: ctrl+shift+k"),
    ("B025", "rule.md", false, "Session: per-request"),
    ("B026", "rule.md", true, "pin: 1234"),
    ("B027", "rule.md", false, "pin: latest"),
    ("B028", "rule.md", false, "| password | hunter22 |"),
    ("B029", "rule.md", false, "Authorization: Bearer <token>"),
    (
        "B030",
        "rule.md",
        true,
        "Authorization: Bearer abcdef0123456789abcd",
    ),
    (
        "B031",
        "rule.md",
        false,
        "Authorization: Bearer ${API_TOKEN}",
    ),
    (
        "B032",
        "rule.md",
        false,
        "Authorization: Bearer YOUR_API_TOKEN_123456",
    ),
    (
        "B033",
        "rule.md",
        true,
        "Authorization: Basic dXNlcjpodW50ZXIyMg==",
    ),
    (
        "B034",
        "rule.md",
        true,
        "https://deploy:hunter22@git.example.com/repo.git",
    ),
    (
        "B035",
        "rule.md",
        false,
        "git clone ssh://git@github.com/org/repo.git",
    ),
    (
        "B036",
        "rule.md",
        false,
        "postgres://app:<password>@localhost:5432/app",
    ),
    (
        "B037",
        "rule.md",
        false,
        "postgres://app:${DB_PASSWORD}@localhost:5432/app",
    ),
    ("B038", "rule.md", false, "https://user:pass@example.com"),
    (
        "B039",
        "rule.md",
        false,
        "[API](https://api.example.com/v1/items?api_key=YOUR_API_KEY)",
    ),
    (
        "B040",
        "rule.md",
        true,
        "https://api.example.com/v1/items?api_key=abc123def456ghi",
    ),
    (
        "B041",
        "rule.md",
        false,
        "https://example.com/list?sort_key=name&page=2",
    ),
    (
        "B042",
        "rule.md",
        false,
        "https://example.com/search?q=token&page=2",
    ),
    (
        "B043",
        "rule.md",
        false,
        "Known prefixes: ghp_, github_pat_, sk-, xoxb-, AKIA.",
    ),
    ("B044", "rule.md", false, "`ghp_[A-Za-z0-9]{36}`"),
    ("B045", "rule.md", true, "@GHP@"),
    ("B046", "rule.md", true, "@GITHUB_PAT@"),
    (
        "B047",
        "rule.md",
        false,
        "Anthropic keys start with sk-ant-api03-...",
    ),
    ("B048", "rule.md", true, "@ANTHROPIC@"),
    ("B049", "rule.md", true, "@SLACK@"),
    ("B050", "rule.md", true, "@AWS@"),
    ("B051", "rule.md", true, "@GOOGLE@"),
    ("B052", "rule.md", true, "@JWT@"),
    (
        "B053",
        "rule.md",
        false,
        "Tokens look like eyJ... and expire.",
    ),
    ("B054", "rule.md", false, "@MASKED_GHP@"),
    ("B055", "rule.md", true, "password: pässwört99"),
    ("B056", "rule.md", false, "Passwort: geheim123"),
    (
        "B057",
        "commands/verify.md",
        false,
        "5. **Secrets scan**: grep the diff (`git diff HEAD` plus untracked files) for key patterns such as `AKIA[0-9A-Z]{16}`, `sk-[A-Za-z0-9]{20,}`, `ghp_[A-Za-z0-9]{30,}`, `xox[bp]-`, `-----BEGIN .*PRIVATE KEY-----`...",
    ),
    (
        "B058",
        "rule.md",
        true,
        "```bash\nDB_PASSWORD=hunter22 npm start\n```",
    ),
    (
        "B059",
        "rule.md",
        false,
        "```bash\nexport TOKEN=$TOKEN\n```",
    ),
    (
        "B060",
        "rule.md",
        true,
        "```sh\ncurl -u admin:hunter22 https://api.example.com\n```",
    ),
    (
        "B061",
        "rule.md",
        false,
        "```sh\ncurl \"https://api.example.com/v1?token=$API_TOKEN\"\n```",
    ),
    (
        "B062",
        "rule.md",
        true,
        "```js\nconst password = \"hunter22\";\n```",
    ),
    ("B063", "rule.md", false, "```ts\ntoken: string;\n```"),
    ("B064", "rule.md", false, "```\ntoken: string;\n```"),
    ("B065", "rule.md", true, "```\nTOKEN=$UnlabeledSecret\n```"),
    ("B066", "rule.md", false, "```text\nToken: required\n```"),
    (
        "B067",
        "rule.md",
        true,
        "```yaml\npassword: correct horse battery\n```",
    ),
    (
        "B068",
        "rule.md",
        false,
        "```yaml\ntoken: ${{ secrets.GITHUB_TOKEN }}\n```",
    ),
    (
        "B069",
        "rule.md",
        false,
        "```python\napi_key = os.environ[\"API_KEY\"]\n```",
    ),
    (
        "B070",
        "rule.md",
        true,
        "```python\nAPI_KEY = \"abc123def456\"\n```",
    ),
    ("B071", "rule.md", true, "```toml\ntoken = 12345678\n```"),
    ("B072", "rule.md", false, "    password: string"),
    (
        "B073",
        "rule.md",
        false,
        "```js\nitem[entry.item.keyField] = 'impeccable-live-' + index;\n```",
    ),
    ("B074", "run.sh", true, "export DB_PASSWORD=correcthorse"),
    ("B075", "run.sh", true, "DB_PASSWORD=hunter22 npm start"),
    (
        "B076",
        "run.sh",
        true,
        "API_TOKEN=abc123def456 node server.js",
    ),
    ("B077", "run.sh", true, "PASSWORD=letmein ./start.sh"),
    (
        "B078",
        "run.sh",
        true,
        "BAO_TOKEN=baoopaque # rotate monthly",
    ),
    ("B079", "run.sh", false, "password = descriptive slug"),
    ("B080", "run.sh", true, "token = 'quoted two word secret'"),
    ("B081", "run.sh", true, "export SECRET='$TOKEN'"),
    ("B082", "run.sh", false, "TOKEN=\"${TOKEN:-}\""),
    ("B083", "run.sh", false, "PASSWORD=$(cat /run/secrets/db)"),
    ("B084", "run.sh", false, "TOKEN=`gh auth token`"),
    ("B085", "run.sh", false, "export TOKEN=changeme"),
    ("B086", "run.sh", false, "export API_KEY=xxxxxxxx"),
    ("B087", "run.sh", false, "export API_KEY=your-api-key"),
    (
        "B088",
        "run.sh",
        true,
        "export SESSION_SECRET=prod.s3cr3tval",
    ),
    ("B089", "run.sh", true, "export PASSWORD=Pa[ss]w0rd"),
    ("B090", "run.sh", false, "export PWD=/home/me/project"),
    (
        "B091",
        "run.sh",
        false,
        "GOOGLE_APPLICATION_CREDENTIALS=/home/me/.config/gcloud/key.json",
    ),
    (
        "B092",
        "run.sh",
        false,
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS=128000",
    ),
    ("B093", "run.sh", false, "SESSION_TIMEOUT=3600000"),
    ("B094", "run.sh", false, "AUTH_TYPE=oauth2-pkce"),
    (
        "B095",
        "run.sh",
        false,
        "if [ \"$PASSWORD\" = \"hunter22\" ]; then",
    ),
    (
        "B096",
        "run.sh",
        false,
        "curl -H \"Authorization: Bearer $API_TOKEN\" https://api.example.com",
    ),
    ("B097", "run.sh", true, "PIN=\"0000\""),
    ("B098", "run.ps1", true, "$env:API_KEY = \"abc123def456\""),
    (
        "B099",
        "sample.env",
        true,
        "DB_PASSWORD=\"hunter 22 with spaces\"",
    ),
    ("B100", "sample.env", true, "# DB_PASSWORD=hunter22"),
    ("B101", "sample.env", false, "API_KEY="),
    ("B102", "sample.env", false, "DEBUG=true"),
    (
        "B103",
        "run.sh",
        true,
        "export DB_PASSWORD=hunter22\r\necho ok\r\n",
    ),
    (
        "B104",
        "app.js",
        true,
        "const password = \"correct horse battery staple\";",
    ),
    ("B105", "app.js", true, "const apiSecret = `s3cr3tvalue99`;"),
    (
        "B106",
        "app.js",
        false,
        "const header = `Bearer ${tokenValue}`;",
    ),
    (
        "B107",
        "live-browser.js",
        false,
        "            item[entry.item.keyField] = 'impeccable-live-' + index;",
    ),
    (
        "B108",
        "app.js",
        false,
        "const sessionKey = prefix + '-session';",
    ),
    (
        "B109",
        "app.js",
        false,
        "config.keyField = 'id-column-name';",
    ),
    (
        "B110",
        "app.js",
        false,
        "const STORAGE_KEY = 'zaino.settings.v1';",
    ),
    ("B111", "app.jsx", false, "<li key=\"item-header\">"),
    (
        "B112",
        "app.js",
        true,
        "function login(password = 'hunter22') {",
    ),
    ("B113", "app.js", false, "if (password === 'hunter22') {"),
    (
        "B114",
        "app.js",
        false,
        "const token = process.env.API_TOKEN;",
    ),
    (
        "B115",
        "app.js",
        true,
        "headers: { Authorization: 'Bearer abcdef0123456789abcd' }",
    ),
    ("B116", "app.js", true, "this.password = \"hunter22\";"),
    ("B117", "app.js", true, "obj['password'] = 'hunter22';"),
    ("B118", "app.js", false, "const token = 'required';"),
    (
        "B119",
        "app.js",
        false,
        "const token = isProd ? 'prodtoken123' : 'devtoken456';",
    ),
    ("B120", "app.ts", false, "password: z.string().min(8),"),
    ("B121", "app.js", true, "const password = 'pässwört99';"),
    (
        "B122",
        "app.js",
        true,
        concat!("const password = 'hunter22' // ", "TO", "DO rotate"),
    ),
    ("B123", "app.ts", false, "apiKey?: string;"),
    ("B124", "config.yaml", true, "api_key: abc123def456"),
    ("B125", "config.yaml", true, "password: \"hunter22\""),
    (
        "B126",
        "config.yaml",
        true,
        "  password: hunter22  # prod db",
    ),
    ("B127", "config.yaml", false, "password: *default_password"),
    ("B128", "config.yaml", true, "token: &tok abc123def456"),
    ("B129", "config.yaml", false, "password: ${DB_PASSWORD}"),
    ("B130", "config.yaml", false, "token: string"),
    ("B131", "config.yaml", false, "api_key: null"),
    (
        "B132",
        "config.yaml",
        true,
        "password: correct horse battery staple",
    ),
    (
        "B133",
        "config.yaml",
        true,
        "auth: { username: admin, password: hunter22 }",
    ),
    (
        "B134",
        "config.yaml",
        false,
        "token_endpoint: https://auth.example.com/oauth/token",
    ),
    ("B135", "config.yaml", true, "- token: @GHP@"),
    ("B136", "config.toml", true, "api_key = \"abc123def456\""),
    (
        "B137",
        "config.toml",
        true,
        "db = { user = \"app\", password = \"hunter22\" }",
    ),
    (
        "B138",
        "config.toml",
        true,
        "database.password = \"hunter22\"",
    ),
    ("B139", "config.toml", true, "token = 12345678"),
    ("B140", "app.ini", true, "password=hunter22"),
    ("B141", "app.properties", true, "db.password = hunter22"),
    ("B142", "app.ini", false, "auth_type = token"),
    ("B143", "notes.txt", true, "password: hunter22"),
    ("B144", "notes.txt", false, "Token: required"),
    ("B145", "data.json", true, "  \"password\": \"hunter22\","),
    ("B146", "data.json", true, "{\"token\":\"abc123def456ghi\"}"),
    (
        "B147",
        "data.json",
        false,
        "  \"keyField\": \"id-column-name\",",
    ),
    ("B148", "data.json", true, "  \"password\": 12345678,"),
    (
        "B149",
        "data.json",
        false,
        "  \"api_key\": \"your-api-key\"",
    ),
    (
        "B150",
        "config.yaml",
        true,
        "client_secret: |\n  s3cr3tvalue99",
    ),
    (
        "B151",
        "setup.md",
        false,
        "```bash\nexport TOKEN=$TOKEN\n```",
    ),
    (
        "B152",
        "setup.md",
        false,
        "```js\nconst sessionKey = prefix + '-session';\n```",
    ),
];

#[test]
fn audit_text_cases() -> Result<(), ImportError> {
    let mut failures = Vec::new();
    for &(id, filename, flag, source) in CASES {
        let source = synthetic_case_source(source);
        let path = Path::new(filename);
        let mut report = ImportReport::default();
        let actual = if id <= "B073" {
            sanitize_markdown_secrets(path, &source, &mut Replace, &mut report)?
        } else {
            sanitize_support_file_secrets(path, &source, &mut Replace, &mut report)?
        };
        let matched = !report.replaced_secrets.is_empty();
        let expected = match id {
            "B014" => Some("password: `${VAR}`"),
            "B103" => Some("export DB_PASSWORD=${VAR}\r\necho ok\r\n"),
            "B150" => Some("client_secret: |\n  ${VAR}"),
            _ if !flag => Some(source.as_str()),
            _ => None,
        };
        if matched != flag
            || actual.is_none()
            || expected.is_some_and(|expected| actual.as_deref() != Some(expected))
            || !report.skipped_secrets.is_empty()
            || !report.skipped_files.is_empty()
            || !report.warnings.is_empty()
        {
            failures.push(id);
        }
    }
    assert!(failures.is_empty(), "failed audit cases: {failures:?}");
    Ok(())
}

#[test]
fn audit_pem_ranges() -> Result<(), ImportError> {
    let path = Path::new("rule.md");
    let begin = format!("-----{} {}-----", "BEGIN", "PRIVATE KEY");
    let end = format!("-----{} {}-----", "END", "PRIVATE KEY");
    let rsa_begin = format!("-----{} {}-----", "BEGIN", "RSA PRIVATE KEY");
    let rsa_end = format!("-----{} {}-----", "END", "RSA PRIVATE KEY");
    let body = ["MIIE", "vQIBADANBgkqhkiG9w0BAQEFAASC", "fake"].concat();
    for (id, source, expected, skipped) in [
        (
            "P1",
            format!("```text\n{begin}\n{body}\n{end}\n```\n"),
            "```text\n```\n".to_owned(),
            1,
        ),
        (
            "P2",
            format!(
                "Never commit `{rsa_begin}` blocks.\na\nb\nc\nd\ne\nThey end with `{rsa_end}`.\n"
            ),
            String::new(),
            0,
        ),
        (
            "P3",
            format!(r"const PEM_RE = /{begin}[\s\S]+?{end}/g;"),
            String::new(),
            0,
        ),
        ("P4", format!("{begin}\n\n{body}\n"), String::new(), 1),
        (
            "P6",
            format!("```text\n{begin}\n{body}\n```\nKeep this.\nEnds with `{end}`.\n"),
            format!("```text\n```\nKeep this.\nEnds with `{end}`.\n"),
            1,
        ),
    ] {
        let mut report = ImportReport::default();
        let actual = if id == "P3" {
            sanitize_support_file_secrets(Path::new("scan.js"), &source, &mut Replace, &mut report)?
        } else {
            sanitize_markdown_secrets(path, &source, &mut Replace, &mut report)?
        };
        let expected = if skipped == 0 { source } else { expected };
        assert_eq!(actual.as_deref(), Some(expected.as_str()), "{id}");
        assert_eq!(report.skipped_secrets.len(), skipped, "{id}");
        assert!(report.replaced_secrets.is_empty(), "{id}");
        if skipped == 0 {
            assert!(report.warnings.is_empty(), "{id}");
        }
    }
    Ok(())
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
fn audit_repeated_jwt_prefixes() -> Result<(), ImportError> {
    let source = "eyJ..".repeat(200_000);
    let mut report = ImportReport::default();
    let start = Instant::now();
    let actual =
        sanitize_support_file_secrets(Path::new("notes.txt"), &source, &mut Replace, &mut report)?;
    assert_eq!(actual.as_deref(), Some(source.as_str()), "P7");
    assert!(report.replaced_secrets.is_empty(), "P7");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "P7 took {:?}",
        start.elapsed()
    );
    Ok(())
}

//! Shell test-command detection and adapter code-fence stripping for tool updates.

/// Returns whether `text` runs a test command in any shell segment.
///
/// The caller provides the shell command from `rawInput.command`, or the tool title.
/// Program and subcommand tokens must match exactly, so `cargo test -p app` matches
/// while `cargo test-assets` and `echo cargo test` do not.
pub(super) fn is_test_command(text: &str) -> bool {
    shell_segments(text)
        .iter()
        .any(|segment| segment_is_test_command(segment))
}

fn shell_segments(command: &str) -> Vec<Vec<String>> {
    let mut segments = Vec::new();
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut has_token = false;
    let mut quote = None;
    let mut chars = command.chars().peekable();

    let flush_token = |tokens: &mut Vec<String>, token: &mut String, has_token: &mut bool| {
        if *has_token {
            tokens.push(std::mem::take(token));
            *has_token = false;
        }
    };
    let flush_segment = |segments: &mut Vec<Vec<String>>, tokens: &mut Vec<String>| {
        if !tokens.is_empty() {
            segments.push(std::mem::take(tokens));
        }
    };

    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                token.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                has_token = true;
            }
            ' ' | '\t' | '\r' => flush_token(&mut tokens, &mut token, &mut has_token),
            ';' | '\n' => {
                flush_token(&mut tokens, &mut token, &mut has_token);
                flush_segment(&mut segments, &mut tokens);
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    let _second = chars.next();
                }
                flush_token(&mut tokens, &mut token, &mut has_token);
                flush_segment(&mut segments, &mut tokens);
            }
            '&' if chars.peek() == Some(&'&') => {
                let _second = chars.next();
                flush_token(&mut tokens, &mut token, &mut has_token);
                flush_segment(&mut segments, &mut tokens);
            }
            _ => {
                token.push(ch);
                has_token = true;
            }
        }
    }
    flush_token(&mut tokens, &mut token, &mut has_token);
    flush_segment(&mut segments, &mut tokens);
    segments
}

fn segment_is_test_command(tokens: &[String]) -> bool {
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.eq_ignore_ascii_case("env") || is_env_assignment(token) {
            index += 1;
        } else {
            break;
        }
    }
    let tokens = &tokens[index..];
    let tokens = if tokens
        .first()
        .is_some_and(|token| token.eq_ignore_ascii_case("run"))
        && tokens.len() > 1
    {
        &tokens[1..]
    } else {
        tokens
    };
    let Some(program) = tokens.first() else {
        return false;
    };
    let mut program = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    if let Some(stripped) = program.strip_suffix(".exe") {
        program = stripped.to_owned();
    }
    let rest = &tokens[1..];

    match program.as_str() {
        "cargo" => subcommand(rest).is_some_and(|(name, trailing)| match name {
            "test" => true,
            "nextest" => subcommand(trailing).is_some_and(|(next, _)| next == "run"),
            _ => false,
        }),
        "npm" | "pnpm" | "yarn" | "bun" => subcommand(rest).is_some_and(|(name, trailing)| {
            name == "test"
                || (name == "run" && subcommand(trailing).is_some_and(|(next, _)| next == "test"))
        }),
        "go" | "dotnet" | "deno" | "mix" | "mvn" | "mvnw" | "gradle" | "gradlew" => {
            subcommand(rest).is_some_and(|(name, _)| name == "test")
        }
        "python" | "python3" | "py" => rest
            .windows(2)
            .any(|pair| pair[0] == "-m" && pair[1].eq_ignore_ascii_case("pytest")),
        "pytest" | "vitest" | "jest" | "rspec" | "phpunit" | "ctest" => true,
        _ => false,
    }
}

fn subcommand(tokens: &[String]) -> Option<(&str, &[String])> {
    let index = tokens
        .iter()
        .position(|token| !token.starts_with('-') && !token.starts_with('+'))?;
    Some((&tokens[index], &tokens[index + 1..]))
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.chars().enumerate().all(|(index, ch)| {
            (ch == '_' || ch.is_ascii_alphanumeric()) && !(index == 0 && ch.is_ascii_digit())
        })
}

/// Some ACP adapters wrap tool output in one Markdown code fence.
/// Remove that wrapper so the tool row and result show the command output.
pub(super) fn clean_tool_output(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut start = 0;
    while start < lines.len() && lines[start].trim().is_empty() {
        start += 1;
    }
    let mut end = lines.len();
    while end > start && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end.saturating_sub(start) < 2 {
        return text.to_owned();
    }
    let Some((marker, opener_len)) = fence_open(lines[start]) else {
        return text.to_owned();
    };
    let Some(closer_len) = fence_close(lines[end - 1], marker) else {
        return text.to_owned();
    };
    if closer_len < opener_len {
        return text.to_owned();
    }
    lines[start + 1..end - 1].join("\n")
}

fn fence_open(line: &str) -> Option<(char, usize)> {
    let line = line.trim();
    let marker = line.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let len = line.chars().take_while(|&ch| ch == marker).count();
    if len < 3 {
        return None;
    }
    let info = &line[len..];
    if info.contains(marker) {
        return None;
    }
    Some((marker, len))
}

fn fence_close(line: &str, marker: char) -> Option<usize> {
    let line = line.trim();
    if line.is_empty() || !line.chars().all(|ch| ch == marker) {
        return None;
    }
    let count = line.chars().count();
    (count >= 3).then_some(count)
}

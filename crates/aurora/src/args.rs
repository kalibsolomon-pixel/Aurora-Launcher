//! Splits user-entered JVM flags and wrapper commands into argument lists.
//!
//! Unlike POSIX shell parsers (such as `shell-words`), `#` never starts a comment
//! (so flags like `-Dcolor=#fff` stay intact), and on Windows backslashes are
//! treated as literal path separators unless they escape a double quote.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgSplitError {
    UnclosedQuote,
    TrailingEscape,
}

impl fmt::Display for ArgSplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgSplitError::UnclosedQuote => f.write_str("Unclosed quote in arguments."),
            ArgSplitError::TrailingEscape => f.write_str("Trailing escape character in arguments."),
        }
    }
}

impl std::error::Error for ArgSplitError {}

/// Splits a command-line string using the current platform's quoting rules.
pub fn split_command_args(input: &str) -> Result<Vec<String>, ArgSplitError> {
    if cfg!(windows) {
        split_windows_args(input)
    } else {
        split_unix_args(input)
    }
}

/// Splits arguments using Windows (MSVCRT) quoting rules:
/// - Whitespace separates tokens outside double quotes.
/// - `#` and `'` are ordinary characters (Windows paths often contain `'`).
/// - Backslashes are literal unless immediately followed by `"`, in which case
///   `2n` backslashes emit `n` backslashes and toggle quoting, and `2n + 1`
///   backslashes emit `n` backslashes and a literal `"`.
pub fn split_windows_args(input: &str) -> Result<Vec<String>, ArgSplitError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if !in_quotes && ch.is_whitespace() {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }

        if ch == '\\' {
            has_token = true;
            let mut backslashes = 1usize;
            while chars.peek() == Some(&'\\') {
                chars.next();
                backslashes += 1;
            }
            if chars.peek() == Some(&'"') {
                for _ in 0..(backslashes / 2) {
                    current.push('\\');
                }
                if backslashes % 2 == 1 {
                    chars.next();
                    current.push('"');
                }
            } else {
                for _ in 0..backslashes {
                    current.push('\\');
                }
            }
            continue;
        }

        if ch == '"' {
            has_token = true;
            in_quotes = !in_quotes;
            continue;
        }

        has_token = true;
        current.push(ch);
    }

    if in_quotes {
        return Err(ArgSplitError::UnclosedQuote);
    }
    if has_token {
        args.push(current);
    }
    Ok(args)
}

/// Splits arguments using POSIX-like quoting rules without `#` comment stripping.
pub fn split_unix_args(input: &str) -> Result<Vec<String>, ArgSplitError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    let mut chars = input.chars();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }

        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => match chars.next() {
                    Some(escaped @ ('"' | '\\' | '$' | '`')) => current.push(escaped),
                    Some('\n') => {},
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    },
                    None => return Err(ArgSplitError::TrailingEscape),
                },
                _ => current.push(ch),
            }
            continue;
        }

        if ch.is_whitespace() {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }

        match ch {
            '\'' => {
                has_token = true;
                in_single = true;
            },
            '"' => {
                has_token = true;
                in_double = true;
            },
            '\\' => match chars.next() {
                Some('\n') => {},
                Some(escaped) => {
                    has_token = true;
                    current.push(escaped);
                },
                None => return Err(ArgSplitError::TrailingEscape),
            },
            _ => {
                has_token = true;
                current.push(ch);
            },
        }
    }

    if in_single || in_double {
        return Err(ArgSplitError::UnclosedQuote);
    }
    if has_token {
        args.push(current);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_preserves_backslashes_and_hashes() {
        assert_eq!(
            split_windows_args(r#"-javaagent:C:\agents\x.jar -Dcolor=#fff -Ddir="C:\My Agents\v1""#),
            Ok(vec![
                r"-javaagent:C:\agents\x.jar".into(),
                "-Dcolor=#fff".into(),
                r"-Ddir=C:\My Agents\v1".into(),
            ])
        );
    }

    #[test]
    fn windows_preserves_apostrophes_and_escaped_quotes() {
        assert_eq!(
            split_windows_args(r#"C:\Users\O'Brien\wrap.exe "-Dmsg=say \"hi\"" "C:\trailing\\""#),
            Ok(vec![
                r"C:\Users\O'Brien\wrap.exe".into(),
                r#"-Dmsg=say "hi""#.into(),
                r"C:\trailing\".into(),
            ])
        );
    }

    #[test]
    fn windows_rejects_unclosed_quote() {
        assert_eq!(split_windows_args(r#"-Dfoo="bar"#), Err(ArgSplitError::UnclosedQuote));
    }

    #[test]
    fn unix_handles_quotes_escapes_and_hashes() {
        assert_eq!(
            split_unix_args(r#"-Dcolor=#fff -Dmsg='a # b' -Dpath="/opt/my dir/a\"b" --flag\ name"#),
            Ok(vec![
                "-Dcolor=#fff".into(),
                "-Dmsg=a # b".into(),
                r#"-Dpath=/opt/my dir/a"b"#.into(),
                "--flag name".into(),
            ])
        );
    }

    #[test]
    fn unix_rejects_unclosed_quote_and_trailing_escape() {
        assert_eq!(split_unix_args("-Dfoo='bar"), Err(ArgSplitError::UnclosedQuote));
        assert_eq!(split_unix_args(r"-Dfoo="), Ok(vec!["-Dfoo=".into()]));
        assert_eq!(split_unix_args(r"-Dfoo=\"), Err(ArgSplitError::TrailingEscape));
    }
}

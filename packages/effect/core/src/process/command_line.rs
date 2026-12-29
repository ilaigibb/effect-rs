//! `effect/process/CommandLine`: the single strings a shell or a Windows program turns back into
//! arguments. The rules depend on what reads the string, not on the platform that builds it, so
//! every function takes a [`Format`].
//!
//! No format is safe for `cmd.exe`, which expands `%NAME%` and reads `^ & | < >` before the
//! program sees its arguments.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::Redacted;

/// One argument, or an environment variable's value. `Debug` never prints a redacted one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Word {
    Plain(OsString),
    Redacted(Redacted<String>),
}

impl Word {
    /// The text itself, a secret included.
    pub fn value(&self) -> &OsStr {
        match self {
            Self::Plain(value) => value,
            Self::Redacted(value) => OsStr::new(value.value()),
        }
    }
}

impl From<&str> for Word {
    fn from(value: &str) -> Self {
        Self::Plain(value.into())
    }
}

impl From<String> for Word {
    fn from(value: String) -> Self {
        Self::Plain(value.into())
    }
}

impl From<&String> for Word {
    fn from(value: &String) -> Self {
        Self::Plain(value.into())
    }
}

impl From<OsString> for Word {
    fn from(value: OsString) -> Self {
        Self::Plain(value)
    }
}

impl From<&OsStr> for Word {
    fn from(value: &OsStr) -> Self {
        Self::Plain(value.into())
    }
}

impl From<&Path> for Word {
    fn from(value: &Path) -> Self {
        Self::Plain(value.into())
    }
}

impl From<PathBuf> for Word {
    fn from(value: PathBuf) -> Self {
        Self::Plain(value.into())
    }
}

impl From<Redacted<String>> for Word {
    fn from(value: Redacted<String>) -> Self {
        Self::Redacted(value)
    }
}

impl From<&Word> for Word {
    fn from(value: &Word) -> Self {
        value.clone()
    }
}

/// What reads the command line. Posix is Effect's default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    /// `sh`, `dash`, `bash` and `zsh`. `fish` reads quoted words the same way.
    #[default]
    Posix,
    /// PowerShell 7.3 or later.
    PowerShell,
    /// The Microsoft C runtime's rules, which most Windows programs split their command line by.
    Windows,
}

/// The message never holds the input, which may be a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandLineError {
    pub reason: Reason,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NulCharacter,
    /// The format cannot carry an argument: a double quote in a Windows program's name, `--%`
    /// for PowerShell, or text that is not Unicode.
    InvalidArgument,
    InvalidEscape,
    UnterminatedQuote,
    UnsupportedSyntax,
}

impl CommandLineError {
    fn new(reason: Reason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}

impl fmt::Display for CommandLineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CommandLineError {}

/// Quotes one argument, to insert it in a command line written by hand. The result holds a
/// redacted word's value.
pub fn quote(word: impl Into<Word>, format: Format) -> Result<String, CommandLineError> {
    let word = word.into();
    Ok(quote_word(
        format,
        checked(&word, || "The argument".into())?,
        false,
    ))
}

/// The command line that runs a program, the first word, with its arguments. The result holds
/// the values of redacted words; [`display`] is the one for logs.
pub fn join(
    words: impl IntoIterator<Item = impl Into<Word>>,
    format: Format,
) -> Result<String, CommandLineError> {
    let words: Vec<Word> = words.into_iter().map(Into::into).collect();
    let mut quoted = Vec::with_capacity(words.len());
    for (index, word) in words.iter().enumerate() {
        let value = checked(word, || format!("Argument {index}"))?;
        if format == Format::PowerShell && index > 0 && value == "--%" {
            return Err(CommandLineError::new(
                Reason::InvalidArgument,
                format!(
                    "Argument {index} is \"--%\", which PowerShell drops when it calls a program"
                ),
            ));
        }
        if format == Format::Windows && index == 0 && value.contains('"') {
            return Err(CommandLineError::new(
                Reason::InvalidArgument,
                "A Windows program name cannot contain a double quote",
            ));
        }
        quoted.push(quote_word(format, value, index == 0));
    }
    Ok(join_words(format, &quoted))
}

/// A command for logs and errors: [`join`] with secrets as `<redacted>` and control characters
/// escaped. Never fails, and is not meant to run.
pub fn display(words: impl IntoIterator<Item = impl Into<Word>>, format: Format) -> String {
    let quoted: Vec<String> = words
        .into_iter()
        .enumerate()
        .map(|(index, word)| match word.into() {
            Word::Redacted(_) => "<redacted>".to_owned(),
            // Escaped after quoting, so the escapes stay inside the quotes.
            Word::Plain(value) => {
                escape_control_characters(&quote_word(format, &value.to_string_lossy(), index == 0))
            }
        })
        .collect();
    join_words(format, &quoted)
}

fn checked(word: &Word, subject: impl Fn() -> String) -> Result<&str, CommandLineError> {
    let value = word.value().to_str().ok_or_else(|| {
        CommandLineError::new(
            Reason::InvalidArgument,
            format!("{} is not Unicode", subject()),
        )
    })?;
    match value.contains('\0') {
        true => Err(CommandLineError::new(
            Reason::NulCharacter,
            format!("{} contains a NUL character", subject()),
        )),
        false => Ok(value),
    }
}

/// Words that sh, bash, zsh or fish read as syntax where a program's name goes.
const RESERVED_WORDS: [&str; 29] = [
    "!",
    "{",
    "}",
    "and",
    "begin",
    "case",
    "coproc",
    "do",
    "done",
    "elif",
    "else",
    "end",
    "esac",
    "fi",
    "for",
    "foreach",
    "function",
    "if",
    "in",
    "nocorrect",
    "not",
    "or",
    "repeat",
    "select",
    "switch",
    "then",
    "time",
    "until",
    "while",
];

fn quote_word(format: Format, value: &str, program: bool) -> String {
    match format {
        Format::Posix if program && RESERVED_WORDS.contains(&value) => format!("'{value}'"),
        Format::Posix => quote_posix(value),
        Format::PowerShell => quote_powershell(value),
        Format::Windows if program && !value.contains('"') => {
            match value.is_empty() || value.contains([' ', '\t']) {
                true => format!("\"{value}\""),
                false => value.to_owned(),
            }
        }
        Format::Windows => quote_windows(value),
    }
}

fn join_words(format: Format, quoted: &[String]) -> String {
    let line = quoted.join(" ");
    match format {
        // Without the call operator, PowerShell reads a quoted program name as a string.
        Format::PowerShell if !quoted.is_empty() => format!("& {line}"),
        _ => line,
    }
}

fn quote_posix(value: &str) -> String {
    let safe = |char: char| char.is_ascii_alphanumeric() || "_@+:,./-".contains(char);
    if !value.is_empty() && value.chars().all(safe) {
        return value.to_owned();
    }
    let mut out = String::from("'");
    for char in value.chars() {
        // Outside the quotes, because fish reads `\'` and `\\` as escapes inside them.
        match char {
            '\'' | '\\' => out.extend(["'\\", char.encode_utf8(&mut [0; 4]), "'"]),
            _ => out.push(char),
        }
    }
    out.push('\'');
    out
}

fn quote_powershell(value: &str) -> String {
    let mut out = String::from("'");
    for char in value.chars() {
        // PowerShell also reads the typographic single quotes as quotes.
        if matches!(char, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(char);
        }
        out.push(char);
    }
    out.push('\'');
    out
}

/// 2n backslashes before a quote mean n backslashes, 2n+1 mean n and a literal quote, and any
/// others are literal.
fn quote_windows(value: &str) -> String {
    if !value.is_empty() && !value.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return value.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for char in value.chars() {
        match char {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        out.push(char);
    }
    out.push_str(&"\\".repeat(backslashes));
    out.push('"');
    out
}

fn escape_control_characters(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for char in value.chars() {
        match char {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", char as u32)),
            _ if char.is_control() => out.push_str(&format!("\\u{:04x}", char as u32)),
            _ => out.push(char),
        }
    }
    out
}

/// Splits a command written as text into words, removing quotes and escapes as a POSIX shell
/// does: Effect's `CommandLine.template` without values. Text that would need a shell, such as
/// `a | b`, `$HOME` or `*`, is an error unless quoted.
pub fn parse(text: &str) -> Result<Vec<String>, CommandLineError> {
    let unsupported = |message: String| CommandLineError::new(Reason::UnsupportedSyntax, message);
    let blank = |char: char| matches!(char, ' ' | '\t' | '\n');

    let mut words: Vec<String> = Vec::new();
    // `None` until the word starts; a quote starts an empty one.
    let mut word: Option<String> = None;
    // The word is unquoted text so far, so it can be the name of a variable assignment.
    let mut plain = true;
    let mut brace_depth = 0;
    let mut quote = None;
    let mut chars = text.chars().peekable();

    while let Some(char) = chars.next() {
        let next = chars.peek().copied();
        match (quote, char) {
            (Some(open), _) if char == open => quote = None,
            (Some('\''), _) => word.get_or_insert_default().push(char),
            (Some(_), '\\') if next.is_some_and(|next| "$`\"\\\n".contains(next)) => {
                chars.next();
                word.get_or_insert_default()
                    .extend(next.filter(|&next| next != '\n'));
            }
            (_, '`') => return Err(unsupported("Command substitution needs a shell".into())),
            (_, '$')
                if next.is_some_and(|next| {
                    next.is_ascii_alphanumeric()
                        || "_{(@*#?$!-".contains(next)
                        || (quote.is_none() && "'\"".contains(next))
                }) =>
            {
                return Err(unsupported(format!(
                    "The expansion \"${}\" needs a shell",
                    next.unwrap_or_default()
                )));
            }
            (Some(_), _) => word.get_or_insert_default().push(char),
            (None, _) if blank(char) => {
                words.extend(word.take());
                plain = true;
                brace_depth = 0;
            }
            (None, '\\') => match chars.next() {
                None => {
                    return Err(CommandLineError::new(
                        Reason::InvalidEscape,
                        "A trailing backslash escapes nothing",
                    ));
                }
                Some('\n') => {}
                Some(escaped) => {
                    word.get_or_insert_default().push(escaped);
                    plain = false;
                }
            },
            (None, '\'' | '"') => {
                quote = Some(char);
                word.get_or_insert_default();
                plain = false;
            }
            (None, '|' | '&' | ';' | '<' | '>' | '(' | ')') => {
                return Err(unsupported(format!(
                    "The operator \"{char}\" needs a shell"
                )));
            }
            (None, '*' | '?' | '[') => {
                return Err(unsupported(format!(
                    "The glob character \"{char}\" needs a shell"
                )));
            }
            (None, '#') if word.is_none() => {
                return Err(unsupported("A comment needs a shell".into()));
            }
            (None, '~') if word.is_none() => {
                return Err(unsupported("Tilde expansion needs a shell".into()));
            }
            (None, '=') if word.is_none() && next.is_some_and(|next| !blank(next)) => {
                return Err(unsupported("A leading \"=\" is expanded by zsh".into()));
            }
            (None, '=')
                if words.is_empty() && plain && word.as_deref().is_some_and(is_assignment) =>
            {
                return Err(unsupported("A variable assignment needs a shell".into()));
            }
            (None, _) => {
                match char {
                    '{' => brace_depth += 1,
                    '}' => brace_depth = (brace_depth - 1).max(0),
                    ',' if brace_depth > 0 => {
                        return Err(unsupported("Brace expansion needs a shell".into()));
                    }
                    '.' if brace_depth > 0 && next == Some('.') => {
                        return Err(unsupported("Brace expansion needs a shell".into()));
                    }
                    _ => {}
                }
                word.get_or_insert_default().push(char);
            }
        }
    }
    if quote.is_some() {
        return Err(CommandLineError::new(
            Reason::UnterminatedQuote,
            "The quote is not closed",
        ));
    }
    words.extend(word);
    Ok(words)
}

/// `name` or `name+`, which an `=` after it assigns to.
fn is_assignment(word: &str) -> bool {
    let name = word.strip_suffix('+').unwrap_or(word);
    name.starts_with(|char: char| char.is_ascii_alphabetic() || char == '_')
        && name
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(value: &str) -> Word {
        Redacted::new(value.to_owned()).into()
    }

    /// The tables below are the cases of Effect's `CommandLine.test.ts`.
    #[test]
    fn quotes_as_effect() {
        let posix = [
            ("plain", "plain"),
            ("path/to.file:1,2@x+y-z_", "path/to.file:1,2@x+y-z_"),
            ("", "''"),
            ("a b", "'a b'"),
            ("it's", r"'it'\''s'"),
            (r"a\b", r"'a'\\'b'"),
            ("=ls", "'=ls'"),
            ("%self", "'%self'"),
            ("{a,b}", "'{a,b}'"),
            ("~", "'~'"),
            ("#x", "'#x'"),
            ("$HOME", "'$HOME'"),
            ("a\nb", "'a\nb'"),
        ];
        let powershell = [
            ("plain", "'plain'"),
            ("", "''"),
            ("it's", "'it''s'"),
            (
                "x\u{2019}; y\u{2018}",
                "'x\u{2019}\u{2019}; y\u{2018}\u{2018}'",
            ),
            ("\u{201A}\u{201B}", "'\u{201A}\u{201A}\u{201B}\u{201B}'"),
            ("$env:HOME `n", "'$env:HOME `n'"),
            ("--%", "'--%'"),
        ];
        let windows = [
            ("plain", "plain"),
            (r"a\b", r"a\b"),
            ("", r#""""#),
            ("a b", r#""a b""#),
            ("a\tb", "\"a\tb\""),
            (r#"a"b"#, r#""a\"b""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r"a b\", r#""a b\\""#),
            (r"a b\\", r#""a b\\\\""#),
        ];
        for (format, cases) in [
            (Format::Posix, &posix[..]),
            (Format::PowerShell, &powershell),
            (Format::Windows, &windows),
        ] {
            for (input, expected) in cases {
                assert_eq!(quote(*input, format).unwrap(), *expected, "{input:?}");
            }
        }
        assert_eq!(quote(secret("a b"), Format::Posix).unwrap(), "'a b'");
        assert_eq!(
            quote("a\0b", Format::Posix).unwrap_err().reason,
            Reason::NulCharacter
        );
    }

    #[test]
    fn joins_as_effect() {
        let git: &[&str] = &["git", "commit", "-m", "fix: don't"];
        let cases: [(&[&str], Format, &str); 11] = [
            (git, Format::Posix, r"git commit -m 'fix: don'\''t'"),
            (
                git,
                Format::PowerShell,
                "& 'git' 'commit' '-m' 'fix: don''t'",
            ),
            (git, Format::Windows, r#"git commit -m "fix: don't""#),
            (&[], Format::Posix, ""),
            (&[], Format::PowerShell, ""),
            (&["time", "x"], Format::Posix, "'time' x"),
            (&["nocorrect", "x"], Format::Posix, "'nocorrect' x"),
            (&["in", "x"], Format::Posix, "'in' x"),
            (
                &[r"C:\Program Files\app.exe"],
                Format::Windows,
                r#""C:\Program Files\app.exe""#,
            ),
            (&[r"C:\tools\"], Format::Windows, r"C:\tools\"),
            (&[""], Format::Windows, r#""""#),
        ];
        for (words, format, expected) in cases {
            assert_eq!(
                join(words.iter().copied(), format).unwrap(),
                expected,
                "{words:?}"
            );
        }

        let failures = [
            (
                join(["echo", "a\0b"], Format::Posix),
                Reason::NulCharacter,
                "Argument 1 contains a NUL character",
            ),
            (
                join([r#"a"b"#], Format::Windows),
                Reason::InvalidArgument,
                "A Windows program name cannot contain a double quote",
            ),
            (
                join(["node", "a", "--%"], Format::PowerShell),
                Reason::InvalidArgument,
                "Argument 2 is \"--%\", which PowerShell drops when it calls a program",
            ),
        ];
        for (result, reason, message) in failures {
            assert_eq!(result, Err(CommandLineError::new(reason, message)));
        }
    }

    #[test]
    fn displays_as_effect() {
        let words = [
            "curl".into(),
            "-H".into(),
            secret("Authorization: hunter2"),
            Word::from("a\nb\u{1b}[2J\0"),
        ];
        assert_eq!(
            display(&words, Format::Posix),
            r"curl -H <redacted> 'a\nb\u001b[2J\u0000'"
        );
        assert_eq!(
            display(&words, Format::PowerShell),
            r"& 'curl' '-H' <redacted> 'a\nb\u001b[2J\u0000'"
        );
        assert_eq!(
            display([r#"a"b"#, "c d"], Format::Windows),
            r#""a\"b" "c d""#
        );
        assert_eq!(display([""; 0], Format::Posix), "");
        assert_eq!(display(["if", "x"], Format::Posix), "'if' x");
        assert_eq!(format!("{:?}", words[2]), "Redacted(<redacted>)");
    }

    #[test]
    fn parses_as_effect() {
        let cases: [(&str, &[&str]); 15] = [
            ("", &[]),
            ("  a \t b  ", &["a", "b"]),
            ("a 'b c' d", &["a", "b c", "d"]),
            (r#"a "b \"c\" \$d \\ \x""#, &["a", r#"b "c" $d \ \x"#]),
            (r"a\ b", &["a b"]),
            (r#"'' """#, &["", ""]),
            ("a''b", &["ab"]),
            ("a\\\nb", &["ab"]),
            ("'a\nb' \"c\nd\"", &["a\nb", "c\nd"]),
            (
                r#"'$HOME' \$HOME "cost$" cost$"#,
                &["$HOME", "$HOME", "cost$", "cost$"],
            ),
            (
                r"find . -exec rm {} \;",
                &["find", ".", "-exec", "rm", "{}", ";"],
            ),
            (
                "env FOO=bar --x=1 a#b x~ '!'",
                &["env", "FOO=bar", "--x=1", "a#b", "x~", "!"],
            ),
            ("'FOO=bar' cmd", &["FOO=bar", "cmd"]),
            ("a\0b c", &["a\0b", "c"]),
            ("if true", &["if", "true"]),
        ];
        for (text, expected) in cases {
            assert_eq!(parse(text).unwrap(), expected, "{text:?}");
        }

        let unsupported = [
            "a | b",
            "a && b",
            "a; b",
            "a >f",
            "(a)",
            "echo $HOME",
            "echo ${x}",
            "echo $(id)",
            "echo `id`",
            "echo \"a $x\"",
            "echo $'a'",
            "ls *.txt",
            "curl x?a=1",
            "ls [ab]",
            "cd ~",
            "echo #x",
            "echo {a,b}",
            "echo a{1..3}",
            "=ls",
            "FOO=bar cmd",
            "FOO+=bar cmd",
        ];
        let failures = unsupported
            .map(|text| (text, Reason::UnsupportedSyntax))
            .into_iter()
            .chain([
                ("'open", Reason::UnterminatedQuote),
                ("a \"b", Reason::UnterminatedQuote),
                ("a\\", Reason::InvalidEscape),
            ]);
        for (text, reason) in failures {
            assert_eq!(parse(text).unwrap_err().reason, reason, "{text:?}");
        }
    }
}

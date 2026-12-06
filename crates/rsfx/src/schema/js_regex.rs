//! Translates a JavaScript regular expression into `regex-lite` syntax with JavaScript meaning.
//!
//! The two dialects agree on most syntax but not on `\s` and `.`, which JavaScript defines over a
//! wider set of whitespace and line terminators. Features `regex-lite` lacks (lookaround,
//! backreferences, Unicode property classes) fail here, so they fail when a parser is built
//! instead of matching differently at runtime.

use regex_lite::Regex;

const JS_WHITESPACE: &str =
    r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
const JS_LINE_TERMINATORS: &str = r"\n\r\x{2028}\x{2029}";

/// Compiles a JavaScript `RegExp(source, flags)` for `test`-style matching.
pub fn compile(source: &str, flags: &str) -> Result<Regex, String> {
    let translated = translate(source, flags)?;
    Regex::new(&translated).map_err(|error| format!("pattern /{source}/{flags} is not supported in Rust: {error}"))
}

fn translate(source: &str, flags: &str) -> Result<String, String> {
    let unsupported = |what: &str| format!("pattern /{source}/{flags} uses {what}, which rsfx cannot check in Rust");
    let dot_all = flags.contains('s');
    let mut out = String::new();
    let inline: String = flags.chars().filter(|flag| matches!(flag, 'i' | 'm')).collect();
    if !inline.is_empty() {
        out.push_str(&format!("(?{inline})"));
    }
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0;
    let mut in_class = false;
    // Where the current class starts in `out`, whether it is negated, and whether it holds S.
    let mut class_start = 0;
    let mut class_negated = false;
    let mut class_has_not_space = false;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                let Some(&next) = chars.get(i + 1) else {
                    return Err(unsupported("a trailing backslash"));
                };
                i += 2;
                match next {
                    's' if in_class => out.push_str(JS_WHITESPACE),
                    's' => out.push_str(&format!("[{JS_WHITESPACE}]")),
                    'S' if in_class && class_negated => {
                        return Err(unsupported(r"\S inside a negated character class"));
                    }
                    'S' if in_class => class_has_not_space = true,
                    'S' => out.push_str(&format!("[^{JS_WHITESPACE}]")),
                    'u' if chars.get(i) == Some(&'{') => {
                        let end = chars[i..].iter().position(|&c| c == '}').ok_or_else(|| unsupported("a bad \\u{} escape"))?;
                        let hex: String = chars[i + 1..i + end].iter().collect();
                        out.push_str(&format!("\\x{{{hex}}}"));
                        i += end + 1;
                    }
                    'u' => {
                        let hex: String = chars.get(i..i + 4).ok_or_else(|| unsupported("a bad \\u escape"))?.iter().collect();
                        out.push_str(&format!("\\x{{{hex}}}"));
                        i += 4;
                    }
                    'p' | 'P' => return Err(unsupported("Unicode property classes")),
                    'k' => return Err(unsupported("named backreferences")),
                    '1'..='9' => return Err(unsupported("backreferences")),
                    '0' => out.push_str(r"\x00"),
                    'c' => return Err(unsupported("control escapes")),
                    'd' | 'D' | 'w' | 'W' | 'b' | 'B' | 'n' | 'r' | 't' | 'f' | 'v' | 'x' => {
                        out.push('\\');
                        out.push(next);
                    }
                    other if other.is_ascii_alphanumeric() => {
                        // JavaScript treats unknown escapes of letters as the letter itself.
                        out.push(other);
                    }
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                continue;
            }
            '[' if !in_class => {
                if chars.get(i + 1) == Some(&']') {
                    out.push_str(r"[^\x00-\x{10FFFF}]");
                    i += 2;
                    continue;
                }
                if chars.get(i + 1) == Some(&'^') && chars.get(i + 2) == Some(&']') {
                    out.push_str(r"[\x00-\x{10FFFF}]");
                    i += 3;
                    continue;
                }
                in_class = true;
                class_start = out.len();
                class_has_not_space = false;
                class_negated = chars.get(i + 1) == Some(&'^');
                out.push('[');
                if class_negated {
                    out.push('^');
                    i += 1;
                }
                // A leading `]` or `[` is literal in JavaScript classes; escape it for Rust.
                if matches!(chars.get(i + 1), Some(']') | Some('[')) {
                    out.push('\\');
                    out.push(chars[i + 1]);
                    i += 1;
                }
            }
            '[' => out.push_str(r"\["),
            ']' if in_class => {
                in_class = false;
                out.push(']');
                if class_has_not_space {
                    // `[aS]` has no Rust spelling once `s` is expanded: match it as `(?:[a]|[^s])`.
                    let class = out.split_off(class_start);
                    let rest = if class == "[]" { String::new() } else { format!("{class}|") };
                    out.push_str(&format!("(?:{rest}[^{JS_WHITESPACE}])"));
                }
            }
            '&' | '~' | '-' if in_class && chars.get(i + 1) == Some(&c) => {
                // Rust reads `&&`, `~~` and `--` inside a class as set operations.
                out.push('\\');
                out.push(c);
            }
            '.' if !in_class => {
                if dot_all {
                    out.push_str(r"[\x00-\x{10FFFF}]");
                } else {
                    out.push_str(&format!("[^{JS_LINE_TERMINATORS}]"));
                }
            }
            '(' if !in_class && chars.get(i + 1) == Some(&'?') => match chars.get(i + 2) {
                Some('=') | Some('!') => return Err(unsupported("lookahead")),
                Some('<') if matches!(chars.get(i + 3), Some('=') | Some('!')) => {
                    return Err(unsupported("lookbehind"));
                }
                Some('<') => {
                    out.push_str("(?P<");
                    i += 3;
                    continue;
                }
                _ => out.push('('),
            },
            other => out.push(other),
        }
        i += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::compile;

    #[test]
    fn javascript_whitespace_and_dot() {
        let trimmed = compile(r"^\S[\s\S]*\S$|^\S$|^$", "").unwrap();
        assert!(!trimmed.is_match("a\u{FEFF}"));
        assert!(trimmed.is_match("a\u{0085}"));
        let dot = compile("^.$", "").unwrap();
        assert!(!dot.is_match("\r"));
        assert!(compile("^.$", "s").unwrap().is_match("\r"));
    }

    #[test]
    fn rejects_what_rust_cannot_run() {
        assert!(compile("(?=a)", "").is_err());
        assert!(compile(r"(a)\1", "").is_err());
        assert!(compile(r"\p{L}", "u").is_err());
    }
}

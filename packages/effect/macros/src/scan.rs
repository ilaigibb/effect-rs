//! The `import!` calls of a Rust file, found by text. `import!` reads it for a file's first call,
//! and rsfx-build, which includes this file, for every call in the workspace, so the two agree.

pub struct FoundImport {
    pub line: usize,
    /// Written `import!` rather than `rsfx::import!`.
    pub bare: bool,
    pub names: Vec<String>,
    pub specifier: String,
}

/// `import!({ A, B as C } from "spec")` calls in Rust source, outside comments.
pub fn find_imports(text: &str) -> Vec<FoundImport> {
    let text = &without_comments(text);
    let mut found = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("import!") {
        let offset = text.len() - rest.len() + at;
        let bare = !text[..offset].ends_with("::");
        rest = &rest[at + "import!".len()..];
        // `import!(` then `{`, with only whitespace between: anything else is prose or a string.
        let Some(open) = rest
            .trim_start()
            .strip_prefix('(')
            .and_then(|call| call.trim_start().strip_prefix('{'))
            .map(|names| rest.len() - names.len() - 1)
        else {
            continue;
        };
        let Some(close) = rest[open..].find('}').map(|at| open + at) else {
            break;
        };
        let after = rest[close + 1..].trim_start();
        let Some(after) = after.strip_prefix("from") else {
            continue;
        };
        let Some(start) = after.find('"') else {
            continue;
        };
        let Some(end) = after[start + 1..].find('"') else {
            continue;
        };
        let names = rest[open + 1..close]
            .split(',')
            .filter_map(|part| part.split_whitespace().next())
            .map(str::to_string)
            .collect();
        found.push(FoundImport {
            line: text[..offset].matches('\n').count() + 1,
            bare,
            names,
            specifier: after[start + 1..start + 1 + end].to_string(),
        });
    }
    found
}

/// `text` with every comment blanked to spaces, keeping its lines and byte offsets. Strings and
/// character literals are skipped, so a `//` inside one is not a comment.
fn without_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut index = 0;
    while index < bytes.len() {
        match (bytes[index], bytes.get(index + 1)) {
            (b'/', Some(b'/')) => {
                let end = text[index..]
                    .find('\n')
                    .map_or(bytes.len(), |at| index + at);
                blank(&mut out, index, end);
                index = end;
            }
            (b'/', Some(b'*')) => {
                let (mut depth, mut end) = (1, index + 2);
                while end < bytes.len() && depth > 0 {
                    match (bytes[end], bytes.get(end + 1)) {
                        (b'/', Some(b'*')) => (depth, end) = (depth + 1, end + 2),
                        (b'*', Some(b'/')) => (depth, end) = (depth - 1, end + 2),
                        _ => end += 1,
                    }
                }
                blank(&mut out, index, end);
                index = end;
            }
            (b'r', Some(b'"' | b'#')) if !continues_ident(bytes, index) => {
                let hashes = bytes[index + 1..]
                    .iter()
                    .take_while(|&&b| b == b'#')
                    .count();
                if bytes.get(index + 1 + hashes) != Some(&b'"') {
                    index += 1;
                    continue;
                }
                let close = format!("\"{}", "#".repeat(hashes));
                let body = index + 2 + hashes;
                index = text[body..]
                    .find(&close)
                    .map_or(bytes.len(), |at| body + at + close.len());
            }
            (b'"', _) => {
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                index += 1;
            }
            // `'"'` and `'\''`; a lifetime (`'a`) has no closing quote.
            (b'\'', Some(b'\\')) => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\'' {
                    index += 1;
                }
                index += 1;
            }
            (b'\'', Some(_)) if bytes.get(index + 2) == Some(&b'\'') => index += 3,
            _ => index += 1,
        }
    }
    String::from_utf8(out).expect("only ASCII bytes were replaced, with ASCII")
}

/// Whether the byte at `index` continues an identifier, as the `r` of `for"` does not.
fn continues_ident(bytes: &[u8], index: usize) -> bool {
    index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_import_calls_in_source() {
        let text = "//! import!({ Doc } from \"x\");\nuse x;\n\nimport!({ Todo, TodoId as Id } from \"@acme/contracts\");\nrsfx::import!({ A }\n  from \"../a.ts\");\nfail(\"`import!` needs {braces}\");";
        let found = find_imports(text);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (
                found[0].line,
                found[0].names.clone(),
                found[0].specifier.as_str()
            ),
            (
                4,
                vec!["Todo".to_string(), "TodoId".to_string()],
                "@acme/contracts"
            )
        );
        assert_eq!((found[1].line, found[1].specifier.as_str()), (5, "../a.ts"));
        assert!(found[0].bare && !found[1].bare);
    }

    #[test]
    fn skips_calls_in_comments_and_reads_past_strings() {
        let text = "/* import!( */ /* nested /* import!({ A } from \"a\") */ */\nlet url = \"http://x\"; let quote = '\"'; let raw = r#\"// \"#;\nimport!({ B } from \"b\");\n// import!({ C } from \"c\");\n";
        let found: Vec<(usize, String)> = find_imports(text)
            .into_iter()
            .map(|import| (import.line, import.specifier))
            .collect();
        assert_eq!(found, [(3, "b".to_string())]);
    }
}

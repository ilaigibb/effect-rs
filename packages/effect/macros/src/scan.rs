//! The `import!` calls of a Rust file, found by text. `import!` reads it for a file's first call,
//! and rsfx-build, which includes this file, for every call in the workspace, so the two agree.

pub struct FoundImport {
    pub line: usize,
    /// The one-based column, in characters, of `import`.
    pub column: usize,
    /// Written `import!` rather than `rsfx::import!`.
    pub bare: bool,
    /// Under a `#[cfg]` or `#[cfg_attr]`, which rustc may leave unexpanded.
    pub gated: bool,
    pub names: Vec<String>,
    pub specifier: String,
}

/// `import!({ A, B as C } from "spec")` calls in Rust source, outside comments and literals, in
/// order. Any delimiter and any spacing rustc accepts.
pub fn find_imports(text: &str) -> impl Iterator<Item = FoundImport> {
    let original = text.to_string();
    let (text, code) = masks(text);
    let (mut from, mut counted, mut line) = (0, 0, 1);
    std::iter::from_fn(move || {
        while let Some(at) = code[from..].find("import") {
            let offset = from + at;
            from = offset + "import".len();
            if continues_ident(code.as_bytes(), offset) {
                continue;
            }
            let Some(found) = call(&text, &code, offset) else {
                continue;
            };
            line += text[counted..offset].matches('\n').count();
            counted = offset;
            let start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
            return Some(FoundImport {
                line,
                column: original
                    .get(start..offset)
                    .map_or(offset - start, |prefix| prefix.chars().count())
                    + 1,
                ..found
            });
        }
        None
    })
}

/// The call whose `import` is at `offset` in `code`, which is `text` with its literals blanked.
fn call(text: &str, code: &str, offset: usize) -> Option<FoundImport> {
    let rest = code[offset + "import".len()..]
        .trim_start()
        .strip_prefix('!')?
        .trim_start();
    let rest = rest.strip_prefix(['(', '[', '{'])?.trim_start();
    let open = code.len() - rest.strip_prefix('{')?.len() - 1;
    let close = open + code[open..].find('}')?;
    let after = code[close + 1..].trim_start().strip_prefix("from")?;
    let quote = code.len() - after.len() + after.find('"')?;
    let end = quote + 1 + code[quote + 1..].find('"')?;
    let names = code[open + 1..close]
        .split(',')
        .filter_map(|part| part.split_whitespace().next())
        .map(str::to_string)
        .collect();
    let (path, gated) = path_and_attributes(code, offset);
    Some(FoundImport {
        line: 0,
        column: 0,
        bare: path == offset,
        gated,
        names,
        specifier: text[quote + 1..end].to_string(),
    })
}

/// Where the path to the `import` at `offset` starts (`rsfx::import`), and whether an attribute
/// before it is a `#[cfg]` or `#[cfg_attr]`.
fn path_and_attributes(code: &str, offset: usize) -> (usize, bool) {
    let mut start = offset;
    while let Some(before) = code[..start].trim_end().strip_suffix("::") {
        let segment = before.trim_end();
        let ident = segment
            .bytes()
            .rev()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if ident == 0 {
            start = before.len();
            break;
        }
        start = segment.len() - ident;
    }
    let (mut at, mut gated) = (start, false);
    while let Some(before) = code[..at].trim_end().strip_suffix(']') {
        let mut depth = 1;
        let Some(open) = before.rfind(|c: char| {
            match c {
                ']' => depth += 1,
                '[' => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        let Some(hash) = before[..open].trim_end().strip_suffix('#') else {
            break;
        };
        let attribute = before[open + 1..].trim_start();
        gated |= attribute.strip_prefix("cfg").is_some_and(|rest| {
            rest.starts_with("_attr")
                || !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        });
        at = hash.len();
    }
    (start, gated)
}

/// `text` with every comment blanked to spaces, then also with the contents of every string and
/// character literal blanked, both keeping lines and byte offsets.
fn masks(text: &str) -> (String, String) {
    let bytes = text.as_bytes();
    let (mut comments, mut literals) = (bytes.to_vec(), bytes.to_vec());
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        let to = to.min(out.len());
        for byte in &mut out[from.min(to)..to] {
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
                blank(&mut comments, index, end);
                blank(&mut literals, index, end);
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
                blank(&mut comments, index, end);
                blank(&mut literals, index, end);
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
                let end = text
                    .get(body..)
                    .and_then(|rest| rest.find(&close))
                    .map_or(bytes.len(), |at| body + at);
                blank(&mut literals, body, end);
                index = end + close.len();
            }
            (b'"', _) => {
                let body = index + 1;
                index = body;
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                blank(&mut literals, body, index);
                index += 1;
            }
            // `'"'` and `'\''`; a lifetime (`'a`) has no closing quote.
            (b'\'', Some(b'\\')) => {
                let body = index + 1;
                index += 2;
                while index < bytes.len() && bytes[index] != b'\'' {
                    index += 1;
                }
                blank(&mut literals, body, index);
                index += 1;
            }
            (b'\'', Some(_)) if bytes.get(index + 2) == Some(&b'\'') => {
                blank(&mut literals, index + 1, index + 2);
                index += 3;
            }
            _ => index += 1,
        }
    }
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    (text(comments), text(literals))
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
        let found: Vec<FoundImport> = find_imports(text).collect();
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
    fn skips_calls_in_comments_and_literals() {
        let text = "/* import!( */ /* nested /* import!({ A } from \"a\") */ */\nlet url = \"http://x\"; let quote = '\"'; let raw = r#\"// \"#;\nconst EXAMPLE: &str = r#\"import!({ E } from \"e\")\"#;\n#[doc = \"import!({ D } from \\\"d\\\")\"]\nimport!({ B } from \"b\");\n// import!({ C } from \"c\");\nreimport!({ R } from \"r\");\n";
        let found: Vec<(usize, String)> = find_imports(text)
            .map(|import| (import.line, import.specifier))
            .collect();
        assert_eq!(found, [(5, "b".to_string())]);
    }

    #[test]
    fn reads_every_token_form_rustc_accepts() {
        let text = "rsfx::import /* note */ ! [{ A } from \"a\"];\n:: rsfx :: import!{{ B } from r#\"b\"#}\nlet é = 1; import ! ( { C } from \"c\" );\n";
        let found: Vec<(usize, usize, bool, String)> = find_imports(text)
            .map(|import| (import.line, import.column, import.bare, import.specifier))
            .collect();
        assert_eq!(
            found,
            [
                (1, 7, false, "a".to_string()),
                (2, 12, false, "b".to_string()),
                (3, 12, true, "c".to_string()),
            ]
        );
    }

    #[test]
    fn marks_calls_under_cfg() {
        let text = "#[cfg(unix)]\n#[allow(unused)]\nrsfx::import!({ A } from \"a\");\n#[cfg_attr(test, allow(unused))] import!({ B } from \"b\");\n#[configured] import!({ C } from \"c\");\nimport!({ D } from \"d\");\n";
        let gated: Vec<bool> = find_imports(text).map(|import| import.gated).collect();
        assert_eq!(gated, [true, true, false, false]);
    }
}

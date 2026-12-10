//! The module `import!` brings an imported RPC group's RPCs in. Plain Rust with no dependencies:
//! rsfx-build's tests include this file to check it names modules as its generator does.

/// The name a group is imported as, in snake_case (`AuthRpcs` is `auth_rpcs`), so two groups of
/// one name imported under two aliases do not clash. Splits words as rsfx-build's `module_name`
/// does, so an unaliased group keeps its module name. A keyword comes back raw (`r#type`).
pub(crate) fn module_name(alias: &str) -> String {
    let chars: Vec<char> = alias.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    for (index, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            words.extend((!current.is_empty()).then(|| std::mem::take(&mut current)));
            continue;
        }
        let boundary = c.is_ascii_uppercase()
            && index.checked_sub(1).map(|at| chars[at]).is_some_and(|p| {
                p.is_ascii_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_ascii_uppercase()
                        && chars.get(index + 1).is_some_and(|n| n.is_ascii_lowercase()))
            });
        if boundary && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        current.push(c.to_ascii_lowercase());
    }
    words.extend((!current.is_empty()).then_some(current));
    let name = words.join("_");
    match name.as_str() {
        "" => "_".into(),
        "crate" | "self" | "super" => format!("{name}_"),
        _ if name.starts_with(|c: char| c.is_ascii_digit()) => format!("_{name}"),
        _ if KEYWORDS.contains(&name.as_str()) => format!("r#{name}"),
        _ => name,
    }
}

/// Rust's keywords, reserved ones and those of later editions included.
pub(crate) const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

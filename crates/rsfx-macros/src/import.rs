//! `import!({ Todo, TodoRpcs } from "@acme/contracts/todos")`. The macro only resolves the
//! specifier; the `rsfx-ts` cache crate knows every export and answers each name with a `use` of
//! its one shared Rust type, or a compile error at the name that says how to fix it.

use std::path::{Path, PathBuf};

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::{Ident, LitStr, Token, braced};

syn::custom_keyword!(from);

struct Import {
    names: Vec<(Ident, Ident)>,
    specifier: LitStr,
}

impl Parse for Import {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let content;
        braced!(content in input);
        let mut names = Vec::new();
        while !content.is_empty() {
            let name: Ident = content.parse()?;
            let alias = match content.parse::<Option<Token![as]>>()? {
                Some(_) => content.parse()?,
                None => name.clone(),
            };
            names.push((name, alias));
            if content.is_empty() {
                break;
            }
            content.parse::<Token![,]>()?;
        }
        input.parse::<from>()?;
        Ok(Self {
            names,
            specifier: input.parse()?,
        })
    }
}

/// What a specifier names, in the cache crate's terms.
enum Target {
    /// A package export: `@acme/contracts` and `./todos`.
    Export { package: String, subpath: String },
    /// A file reached by a relative path: its package and its path inside it.
    File { package: String, path: String },
}

pub fn expand(input: TokenStream) -> TokenStream {
    let import = match syn::parse2::<Import>(input) {
        Ok(import) => import,
        Err(error) => return error.to_compile_error(),
    };
    let fail =
        |message: String| syn::Error::new(import.specifier.span(), message).to_compile_error();
    let Some(crate_dir) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return fail("`import!` runs only under cargo".into());
    };
    let target = match resolve(&import.specifier.value(), &crate_dir) {
        Ok(target) => target,
        Err(message) => return fail(message),
    };
    let span = import.specifier.span();
    let head = match &target {
        Target::Export { package, subpath } => {
            let (package, subpath) = (LitStr::new(package, span), LitStr::new(subpath, span));
            quote!(spec #package #subpath)
        }
        Target::File { package, path } => {
            let (package, path) = (LitStr::new(package, span), LitStr::new(path, span));
            quote!(file #package #path)
        }
    };
    // What the build script resolves when the cache crate has never seen this package.
    let request = LitStr::new(
        &format!("{}\t{}", crate_dir.display(), import.specifier.value()),
        span,
    );
    let cache = crate::crate_path("rsfx_ts", "__private::rsfx_ts");
    import
        .names
        .iter()
        .map(|(name, alias)| {
            // Spanned at the name, so an error from the cache crate points at it.
            let cache: TokenStream = cache
                .parse::<TokenStream>()
                .unwrap()
                .into_iter()
                .map(|mut token| {
                    token.set_span(name.span());
                    token
                })
                .collect();
            quote_spanned!(name.span()=> #cache::__import!(#head #name #alias #request);)
        })
        .collect()
}

fn resolve(specifier: &str, crate_dir: &Path) -> Result<Target, String> {
    if specifier.starts_with('.') || Path::new(specifier).is_absolute() {
        return resolve_file(specifier, crate_dir);
    }
    let mut segments = specifier.splitn(if specifier.starts_with('@') { 3 } else { 2 }, '/');
    let package: Vec<&str> = segments
        .by_ref()
        .take(if specifier.starts_with('@') { 2 } else { 1 })
        .collect();
    let package = package.join("/");
    let subpath = match segments.next() {
        Some(rest) => format!("./{rest}"),
        None => ".".into(),
    };
    Ok(Target::Export { package, subpath })
}

/// A relative specifier, from the crate's directory, with TypeScript's extension rules.
fn resolve_file(specifier: &str, crate_dir: &Path) -> Result<Target, String> {
    let base = crate_dir.join(specifier);
    let mut candidates = vec![base.clone()];
    if let Some(stem) = specifier.strip_suffix(".js") {
        candidates.push(crate_dir.join(format!("{stem}.ts")));
        candidates.push(crate_dir.join(format!("{stem}.tsx")));
    }
    for extension in ["ts", "tsx", "mts"] {
        candidates.push(crate_dir.join(format!("{specifier}.{extension}")));
    }
    candidates.push(base.join("index.ts"));
    let file = candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .and_then(|file| std::fs::canonicalize(file).ok())
        .ok_or_else(|| format!("cannot find `{specifier}` from {}", crate_dir.display()))?;
    let root = file
        .ancestors()
        .skip(1)
        .find(|directory| directory.join("package.json").is_file())
        .ok_or_else(|| {
            format!(
                "`{specifier}` is in no package: no package.json above {}",
                file.display()
            )
        })?;
    let json = std::fs::read_to_string(root.join("package.json")).unwrap_or_default();
    let package = package_name(&json)
        .ok_or_else(|| format!("{} has no \"name\"", root.join("package.json").display()))?;
    let path = file
        .strip_prefix(root)
        .map_err(|_| format!("`{specifier}` is outside its package"))?
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Ok(Target::File { package, path })
}

/// The top-level `"name"` of a package.json. A small scan keeps a JSON parser out of this crate.
fn package_name(json: &str) -> Option<String> {
    let mut depth = 0usize;
    let mut index = 0;
    while index < json.len() {
        match json.as_bytes()[index] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let (text, end) = string_at(json, index)?;
                let rest = json[end..].trim_start();
                if depth == 1 && text == "name" && rest.starts_with(':') {
                    let value = rest[1..].trim_start();
                    return value
                        .starts_with('"')
                        .then(|| string_at(value, 0))
                        .flatten()
                        .map(|(name, _)| name.to_string());
                }
                index = end;
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// The string starting at the quote at `start`, and the index after its closing quote.
fn string_at(json: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = json.as_bytes();
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return Some((&json[start + 1..index], index + 1)),
            _ => index += 1,
        }
    }
    None
}

/// `__import_request!("<requests file>" "<crate dir>\t<specifier>" "<package>")`: the cache crate's
/// answer to a package it has never seen. Records the request, which reruns its build script.
pub fn request(input: TokenStream) -> TokenStream {
    let parser = |input: ParseStream| -> syn::Result<(LitStr, LitStr, LitStr)> {
        Ok((input.parse()?, input.parse()?, input.parse()?))
    };
    let (file, request, package) = match syn::parse::Parser::parse2(parser, input) {
        Ok(parsed) => parsed,
        Err(error) => return error.to_compile_error(),
    };
    let message = match record(Path::new(&file.value()), &request.value()) {
        Ok(()) => format!(
            "`{}` is new to rsfx, which generates it on the next build. Fix: build again",
            package.value()
        ),
        Err(error) => format!(
            "`{}` is new to rsfx, and recording it failed: {error}",
            package.value()
        ),
    };
    syn::Error::new(request.span(), message).to_compile_error()
}

/// Adds `line` to the requests file unless it is there, replacing the file whole.
fn record(file: &Path, line: &str) -> std::io::Result<()> {
    let old = std::fs::read_to_string(file).unwrap_or_default();
    if old.lines().any(|existing| existing == line) {
        return Ok(());
    }
    let temporary = file.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&temporary, format!("{old}{line}\n"))?;
    std::fs::rename(&temporary, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_top_level_package_name() {
        let json = r#"{ "author": { "name": "Ada" }, "name": "@acme/contracts", "x": "\"name\"" }"#;
        assert_eq!(package_name(json).as_deref(), Some("@acme/contracts"));
        assert_eq!(package_name(r#"{ "version": "1" }"#), None);
    }

    #[test]
    fn splits_package_specifiers() {
        let dir = Path::new(".");
        let Ok(Target::Export { package, subpath }) = resolve("@acme/contracts/todos/v2", dir)
        else {
            panic!("a package export");
        };
        assert_eq!(
            (package.as_str(), subpath.as_str()),
            ("@acme/contracts", "./todos/v2")
        );
        let Ok(Target::Export { package, subpath }) = resolve("contracts", dir) else {
            panic!("a package export");
        };
        assert_eq!((package.as_str(), subpath.as_str()), ("contracts", "."));
    }
}

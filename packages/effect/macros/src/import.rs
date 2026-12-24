//! `import!({ Todo, TodoRpcs } from "@acme/contracts/todos")`. The macro only resolves the
//! specifier; the `rsfx` crate knows every export and answers each name with a `use` of
//! its one shared Rust type, or a compile error at the name that says how to fix it.

use std::path::{Path, PathBuf};

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::{Ident, LitStr, Token, braced};

use crate::module_name::module_name;
use crate::scan::{FoundImport, find_imports};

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

/// What a specifier names, in the `rsfx` crate's terms.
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
    // What the build script resolves when the `rsfx` crate has never seen this package.
    let request = LitStr::new(
        &format!(
            "{}\t{}\t{}",
            crate_dir.display(),
            import.specifier.value(),
            std::env::var("CARGO_CRATE_NAME").unwrap_or_default()
        ),
        span,
    );
    let cache = "::rsfx";
    let host = host_call(&crate_dir);
    let imports: TokenStream = import
        .names
        .iter()
        .map(|(name, alias)| {
            // Spanned at the name, so an error from the `rsfx` crate points at it.
            let cache: TokenStream = cache
                .parse::<TokenStream>()
                .unwrap()
                .into_iter()
                .map(|mut token| {
                    token.set_span(name.span());
                    token
                })
                .collect();
            let module = module_ident(alias);
            quote_spanned!(name.span()=> #cache::__import!(#head #name #alias #module #request);)
        })
        .collect();
    quote!(#host #imports)
}

/// `::rsfx::__host!("package" crate "src/lib.rs")` from the first `import!` of each file: the
/// `rsfx` crate answers the one in the crate's root file with the code this crate holds. A first
/// call under `#[cfg]` may not expand, so the next one calls `__host!(... gated)`, an error there.
fn host_call(crate_dir: &Path) -> TokenStream {
    if !proc_macro::is_available() {
        return TokenStream::new();
    }
    let call = proc_macro::Span::call_site();
    let Some(file) = call.local_file() else {
        return TokenStream::new();
    };
    let file = std::fs::canonicalize(&file).unwrap_or(file);
    let found: Vec<FoundImport> = std::fs::read_to_string(&file)
        .map(|text| find_imports(&text).take(2).collect())
        .unwrap_or_default();
    let crate_dir = std::fs::canonicalize(crate_dir).unwrap_or_else(|_| crate_dir.to_path_buf());
    let (Ok(relative), Ok(package), Ok(krate)) = (
        file.strip_prefix(&crate_dir),
        std::env::var("CARGO_PKG_NAME"),
        std::env::var("CARGO_CRATE_NAME"),
    ) else {
        return TokenStream::new();
    };
    // The call's column is where its path starts, at or before its `import`, and well before the
    // next call's on the line.
    let (registers, gated) = match &found[..] {
        [first, ..] if !first.gated => (first, None),
        [_, next] => (next, Some(quote!(gated))),
        _ => return TokenStream::new(),
    };
    if registers.line != call.line() || call.column() > registers.column {
        return TokenStream::new();
    }
    let relative: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let relative = LitStr::new(&relative.join("/"), proc_macro2::Span::call_site());
    let package = LitStr::new(&package, proc_macro2::Span::call_site());
    let krate = Ident::new(&krate, proc_macro2::Span::call_site());
    quote!(::rsfx::__host!(#package #krate #relative #gated);)
}

/// A path the generated arms name, in full or as `<workspace root>\t<path from it>`. Cargo runs
/// rustc from the workspace root for every package under it, and from the package's own folder
/// otherwise, so the path from the root opens this checkout's file unless the cwd is that folder.
/// Then the package is the root's own or sits outside it, and the full path opens it.
fn local(path: &str) -> PathBuf {
    let Some((root, relative)) = path.split_once('\t') else {
        return path.into();
    };
    let real = |dir: PathBuf| std::fs::canonicalize(&dir).unwrap_or(dir);
    let cwd = std::env::current_dir().map(real);
    let own = std::env::var_os("CARGO_MANIFEST_DIR").map(|dir| real(dir.into()));
    match (cwd, own) {
        (Ok(cwd), Some(own)) if cwd != own => relative.into(),
        _ => Path::new(root).join(relative),
    }
}

/// Whether the file at `path` has an `import!`, as the build script finds them.
fn has_import(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| find_imports(&text).next().is_some())
}

/// The module an imported RPC group brings its RPCs in (see [`module_name`]).
fn module_ident(alias: &Ident) -> Ident {
    let text = alias.to_string();
    let name = module_name(text.trim_start_matches("r#"));
    match name.strip_prefix("r#") {
        Some(raw) => Ident::new_raw(raw, alias.span()),
        None => Ident::new(&name, alias.span()),
    }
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

/// `__import_request!("<requests file>" "<request>" "<package>" ["<name>"])`: the `rsfx` crate's
/// answer to a package, or with `name` an export, it has not planned for. Records the request,
/// which reruns its build script.
pub fn request(input: TokenStream) -> TokenStream {
    let parser = |input: ParseStream| -> syn::Result<(LitStr, LitStr, LitStr, Option<LitStr>)> {
        Ok((
            input.parse()?,
            input.parse()?,
            input.parse()?,
            input.parse()?,
        ))
    };
    let (file, request, package, suffix) = match syn::parse::Parser::parse2(parser, input) {
        Ok(parsed) => parsed,
        Err(error) => return error.to_compile_error(),
    };
    let line = match suffix {
        Some(suffix) => format!("{}\t{}", request.value(), suffix.value()),
        None => request.value(),
    };
    // The `__host!` arm of a crate whose root file gained an `import!` sends `#host`.
    let hosts = line.split('\t').nth(1) == Some("#host");
    let message = match record(&local(&file.value()), &line) {
        Ok(()) if hosts => format!(
            "`{}` now holds generated code (its root file has an `import!`). Fix: build again",
            package.value()
        ),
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

/// Adds `line` to the requests file unless it is there, and either way changes the file, which
/// reruns the build script. Crates that build at once each append their line in one write, so none
/// is lost; a line two of them add twice is read once.
fn record(file: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let old = std::fs::read_to_string(file).unwrap_or_default();
    let mut requests = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    match old.lines().any(|existing| existing == line) {
        true => requests.set_modified(std::time::SystemTime::now()),
        false => requests.write_all(format!("{line}\n").as_bytes()),
    }
}

/// `__host_files!{ <modules> }`: the modules of the code a crate holds, each `#[path = ...]` opening
/// this checkout's file. Written in full by the `rsfx` crate, a build folder copied into another
/// checkout would compile the files of the one it came from.
pub fn host_files(input: TokenStream) -> TokenStream {
    use proc_macro2::{Group, Literal, TokenTree};
    let moved = |token| match token {
        TokenTree::Group(group) => {
            let mut moved = Group::new(group.delimiter(), host_files(group.stream()));
            moved.set_span(group.span());
            moved.into()
        }
        TokenTree::Literal(literal) => {
            match syn::parse2::<LitStr>(TokenTree::from(literal.clone()).into()) {
                Ok(path) => {
                    let file = local(&path.value());
                    let file = std::path::absolute(&file).unwrap_or(file);
                    let mut moved = Literal::string(&file.display().to_string());
                    moved.set_span(literal.span());
                    moved.into()
                }
                Err(_) => literal.into(),
            }
        }
        other => other,
    };
    input.into_iter().map(moved).collect()
}

/// `__replan!("<requests file>" "<request>")`: records the request, which has the build script plan
/// where generated code lives again, and expands to nothing.
pub fn replan(input: TokenStream) -> TokenStream {
    let parser =
        |input: ParseStream| -> syn::Result<[LitStr; 2]> { Ok([input.parse()?, input.parse()?]) };
    match syn::parse::Parser::parse2(parser, input) {
        Ok([file, request]) => match record(&local(&file.value()), &request.value()) {
            Ok(()) => TokenStream::new(),
            Err(error) => {
                let message = format!(
                    "rsfx cannot record that its plan is stale in {}: {error}",
                    file.value()
                );
                syn::Error::new(request.span(), message).to_compile_error()
            }
        },
        Err(error) => error.to_compile_error(),
    }
}

/// `__root_import!("<root file>" "<requests file>" "<request>" "<crate>")`, wherever code may name
/// the code `crate` holds: in its other files, and in the crates that depend on it. Nothing while
/// its root file has an `import!` to bring that code, else a request, since the plan is stale.
pub fn root_import(input: TokenStream) -> TokenStream {
    let parser = |input: ParseStream| -> syn::Result<[LitStr; 4]> {
        Ok([
            input.parse()?,
            input.parse()?,
            input.parse()?,
            input.parse()?,
        ])
    };
    let [root, file, request, krate] = match syn::parse::Parser::parse2(parser, input) {
        Ok(parsed) => parsed,
        Err(error) => return error.to_compile_error(),
    };
    let root = local(&root.value());
    if has_import(&root) {
        return TokenStream::new();
    }
    let message = match record(&local(&file.value()), &request.value()) {
        Ok(()) => format!(
            "{} has no `import!` now to bring the Rust code `{}` holds, which rsfx plans for again on the next build. Fix: build again",
            root.display(),
            krate.value()
        ),
        Err(error) => format!(
            "{} lost its `import!`, and recording it failed: {error}",
            root.display()
        ),
    };
    syn::Error::new(proc_macro2::Span::call_site(), message).to_compile_error()
}

/// `__home_dependency!(krate "package" name [planned importers] [renaming crates] "<root file>"
/// "<requests file>" "<request>" { uses })`: `uses` when the importing crate can name `krate`, the
/// crate of `package` that defines `name`'s Rust item, and `krate`'s root file (if it holds
/// generated code) still brings it. A crate that renames `krate` gets an error that says not to,
/// since generated code names it by its own name. Else a crate the build script did not plan for,
/// or one whose `krate` no longer brings its code, records a request, since the plan is stale, and
/// any other gets an error at `name` that says to depend on `package`.
pub fn home_dependency(input: TokenStream) -> TokenStream {
    type Parsed = (
        Ident,
        LitStr,
        Ident,
        Vec<Ident>,
        Vec<Ident>,
        [LitStr; 3],
        TokenStream,
    );
    let parser = |input: ParseStream| -> syn::Result<Parsed> {
        let (krate, package, name) = (input.parse()?, input.parse()?, input.parse()?);
        let idents = |input: ParseStream| -> syn::Result<Vec<Ident>> {
            let list;
            syn::bracketed!(list in input);
            let mut idents = Vec::new();
            while !list.is_empty() {
                idents.push(list.parse()?);
            }
            Ok(idents)
        };
        let (planned, renaming) = (idents(input)?, idents(input)?);
        let strings = [input.parse()?, input.parse()?, input.parse()?];
        let uses;
        braced!(uses in input);
        Ok((
            krate,
            package,
            name,
            planned,
            renaming,
            strings,
            uses.parse()?,
        ))
    };
    let (krate, package, name, planned, renaming, [root, file, request], uses) =
        match syn::parse::Parser::parse2(parser, input) {
            Ok(parsed) => parsed,
            Err(error) => return error.to_compile_error(),
        };
    let (krate, package) = (krate.to_string(), package.value());
    let here = std::env::var("CARGO_CRATE_NAME").unwrap_or_default();
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|dir| PathBuf::from(dir).join("Cargo.toml"))
        .unwrap_or_default();
    if here == krate {
        // Cargo sets neither for a library, which names itself `crate`: `::name` is not itself.
        let library = std::env::var("CARGO_PKG_NAME").is_ok_and(|here| here == package)
            && std::env::var_os("CARGO_BIN_NAME").is_none()
            && std::env::var_os("CARGO_TARGET_TMPDIR").is_none();
        return match library {
            true => within_crate(uses, &krate),
            false => uses,
        };
    }
    if renaming.iter().any(|renamer| *renamer == here) {
        let message = format!(
            "`{name}` lives in the Rust crate `{krate}`, which {} renames, and rsfx names a crate by its own name. Fix: depend on `{package}` without renaming it",
            manifest.display()
        );
        return syn::Error::new(name.span(), message).to_compile_error();
    }
    let root = local(&root.value());
    let manifest_text = std::fs::read_to_string(&manifest).unwrap_or_default();
    if depends_on(&manifest_text, &krate) || depends_on(&manifest_text, &package.replace('-', "_"))
    {
        if root.as_os_str().is_empty() || has_import(&root) {
            return uses;
        }
        let root = root.display();
        let message = match record(&local(&file.value()), &request.value()) {
            Ok(()) => format!(
                "{root} has no `import!` now to bring the Rust code `{krate}` holds, which rsfx plans for again on the next build. Fix: build again"
            ),
            Err(error) => format!("{root} lost its `import!`, and recording it failed: {error}"),
        };
        return syn::Error::new(name.span(), message).to_compile_error();
    }
    // A Rust type's own crate plans nothing: its importers must depend on it.
    let message = if planned.is_empty() || planned.iter().any(|importer| *importer == here) {
        format!(
            "`{name}` lives in the Rust crate `{krate}`. Fix: add `{package}` to [dependencies] in {}",
            manifest.display()
        )
    } else {
        let line = format!("{}\t{name}", request.value());
        match record(&local(&file.value()), &line) {
            Ok(()) => format!(
                "`{name}` has an importer rsfx has not planned for, which it does on the next build. Fix: build again"
            ),
            Err(error) => format!("`{name}` has a new importer, and recording it failed: {error}"),
        }
    };
    syn::Error::new(name.span(), message).to_compile_error()
}

/// `uses` with each `use ::krate` as `use crate`.
fn within_crate(uses: TokenStream, krate: &str) -> TokenStream {
    use proc_macro2::TokenTree;
    let tokens: Vec<TokenTree> = uses.into_iter().collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut at = 0;
    while at < tokens.len() {
        if let [
            TokenTree::Ident(keyword),
            TokenTree::Punct(first),
            TokenTree::Punct(second),
            TokenTree::Ident(name),
            ..,
        ] = &tokens[at..]
            && keyword == "use"
            && first.as_char() == ':'
            && second.as_char() == ':'
            && name == krate
        {
            out.push(tokens[at].clone());
            out.push(TokenTree::Ident(Ident::new("crate", name.span())));
            at += 4;
            continue;
        }
        out.push(tokens[at].clone());
        at += 1;
    }
    out.into_iter().collect()
}

/// Whether a crate of this Cargo.toml can name `krate`: the package's own tests and binaries can,
/// and so can any crate with a key of that name, as a dependency has (`krate = ...`,
/// `krate.workspace = true`, `[dependencies.krate]`). A scan keeps a TOML parser out of this
/// crate; a feature of that name counts too, and then rustc reports the missing crate itself.
fn depends_on(manifest: &str, krate: &str) -> bool {
    let named = |text: &str| text.trim().trim_matches(['"', '\'']).replace('-', "_") == krate;
    manifest.lines().any(|line| {
        // No crate name or key holds a `#`, so one starts a comment.
        let line = line.split('#').next().unwrap_or_default().trim();
        match line.strip_prefix('[') {
            Some(table) => named(table.trim_end_matches(']').rsplit('.').next().unwrap_or("")),
            None => match line.split_once('=') {
                Some((key, value)) if key.trim() == "name" => named(value),
                _ => named(line.split(['=', '.']).next().unwrap_or("")),
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_is_any_key_that_names_the_crate() {
        let manifest = "[package]\nname = \"engine\" # the App's\n\n[dependencies]\nmodrinth-content-management.workspace = true\n\"serde\" = \"1\"\n\n[target.'cfg(unix)'.dependencies.presence]\npath = \"../presence\"\n\n[dependencies.catalog] # contract owner\npath = \"../catalog\"\n";
        for krate in [
            "engine",
            "modrinth_content_management",
            "serde",
            "presence",
            "catalog",
        ] {
            assert!(depends_on(manifest, krate), "{krate}");
        }
        assert!(!depends_on(manifest, "tokio"));
    }

    #[test]
    fn a_library_names_its_own_items_from_crate() {
        let uses = quote!(
            use ::owner::Id as OwnId;
            use ::other::owner::Id as Other;
        );
        assert_eq!(
            within_crate(uses, "owner").to_string(),
            quote!(
                use crate::Id as OwnId;
                use ::other::owner::Id as Other;
            )
            .to_string()
        );
    }

    #[test]
    fn reads_the_top_level_package_name() {
        let json = r#"{ "author": { "name": "Ada" }, "name": "@acme/contracts", "x": "\"name\"" }"#;
        assert_eq!(package_name(json).as_deref(), Some("@acme/contracts"));
        assert_eq!(package_name(r#"{ "version": "1" }"#), None);
    }

    #[test]
    fn crates_recording_at_once_keep_every_request() {
        let file = std::env::temp_dir().join(format!("rsfx-requests-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for line in 0..25 {
                        record(&file, &format!("crate{thread}\t@acme/{line}")).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let _ = std::fs::remove_file(&file);
        let lines: std::collections::BTreeSet<&str> = text.lines().collect();
        assert_eq!(lines.len(), 200);
    }

    #[test]
    fn module_names_follow_the_alias() {
        let module = |alias: &str| module_ident(&Ident::new(alias, proc_macro2::Span::call_site()));
        assert_eq!(module("AuthRpcs").to_string(), "auth_rpcs");
        assert_eq!(module("HTTPRpcs").to_string(), "http_rpcs");
        assert_eq!(module("Type").to_string(), "r#type");
        assert_eq!(module("__").to_string(), "_");
        assert_eq!(module("Gen").to_string(), "r#gen");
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

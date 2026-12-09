//! Turns a [`World`] into the cache: one Rust file per TypeScript file, and the cache crate's
//! module tree with the `__import!` macro that `rsfx::import!` expands to.
//!
//! Every schema, constant and RPC group has one home file, so it is one Rust item: other files
//! re-export it, and a schema used inside another one names the home's type instead of copying it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use rsfx::codegen;
use rsfx::schema::{MultiDocument, Representation};
use serde_json::Value;

use crate::Config;
use crate::world::{Export, ItemKind, RpcItem, Unsupported, World};

/// The generated Rust for one TypeScript file.
#[derive(Debug)]
pub struct RustFile {
    /// The TypeScript file as `<package name>/<path in package>`.
    pub key: String,
    pub source: PathBuf,
    /// Where the file lives in the cache.
    pub path: PathBuf,
    /// Module path in the cache crate, under `__files`.
    pub module: Vec<String>,
    pub content: String,
    pub exports: Vec<Exported>,
    /// The exports this file defines rather than re-exports.
    pub defines: Vec<String>,
    /// The exports that are RPC groups: each comes with the module of its RPCs.
    pub groups: Vec<String>,
    /// The schemas this file defines that Rust can use, as `(export, Rust item)`.
    pub schemas: Vec<(String, String)>,
}

/// One export of a file, as `import!` brings it in.
#[derive(Debug)]
pub struct Exported {
    pub name: String,
    /// Its Rust item: the real one, or a placeholder that fails wherever it is used. `None` when
    /// no Rust name can hold it.
    pub item: Option<String>,
    /// Why it cannot be used in Rust. Its placeholder fails with this where it is used.
    pub unusable: Option<String>,
    /// For an RPC group that crosses: each RPC Rust cannot make, with why.
    pub unusable_rpcs: Vec<(String, String)>,
}

/// A package export (`@acme/contracts/todos`) and the file it resolves to.
#[derive(Debug)]
pub struct Specifier {
    pub package: String,
    pub subpath: String,
    pub file: usize,
}

impl Specifier {
    pub fn text(&self) -> String {
        format!("{}{}", self.package, &self.subpath[1..])
    }
}

#[derive(Debug)]
pub struct Generated {
    pub files: Vec<RustFile>,
    pub specifiers: Vec<Specifier>,
    /// The cache crate's `lib.rs` body.
    pub lib: String,
}

pub fn generate(world: &World, config: &Config) -> Result<Generated, String> {
    let cache = &config.cache;
    let representations = world
        .representations
        .iter()
        .map(|value| serde_json::from_value::<Representation>(value.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Effect wrote a schema document rsfx cannot read: {error}"))?;
    let mut document: MultiDocument = serde_json::from_value(serde_json::json!({
        "representations": [],
        "references": world.references,
    }))
    .map_err(|error| format!("Effect wrote a schema document rsfx cannot read: {error}"))?;

    let modules: Vec<Vec<String>> = world
        .files
        .iter()
        .map(|file| file_module(&world.packages[file.package].name, &file.file))
        .collect();
    let module_path = |file: usize| format!("crate::__files::{}", modules[file].join("::"));
    let file_key = |file: usize| {
        let file = &world.files[file];
        format!("{}/{}", world.packages[file.package].name, file.file)
    };
    let reference_of = |item: usize| match &world.items[item].kind {
        ItemKind::Schema { representation } => world.representations[*representation]["$ref"]
            .as_str()
            .map(str::to_string),
        ItemKind::Constant { .. } | ItemKind::RpcGroup { .. } => None,
    };

    // Which items cross: each one generated alone, with everything it reaches. A group crosses
    // when its RPCs can be named, and then each RPC crosses or not on its own.
    let mut failed: HashMap<usize, String> = HashMap::new();
    let mut rpc_problems: HashMap<usize, Vec<Option<String>>> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        let result = match &item.kind {
            ItemKind::Schema { representation } => {
                document.representations = vec![representations[*representation].clone()];
                codegen::generate(&document, std::slice::from_ref(&item.name))
                    .map(drop)
                    .map_err(|errors| join_errors(&errors))
            }
            ItemKind::RpcGroup { rpcs } => {
                let problems = name_problems(rpcs)
                    .into_iter()
                    .zip(rpcs)
                    .map(|(problem, rpc)| {
                        problem.or_else(|| rpc_problem(rpc, &representations, &mut document))
                    })
                    .collect();
                rpc_problems.insert(index, problems);
                Ok(())
            }
            ItemKind::Constant { value } => constant(&item.name, value).map(drop),
        };
        if let Err(reason) = result {
            failed.insert(index, reason);
        }
    }
    // Something that fails because it uses a schema that fails names that schema: the fix is there.
    let bad_references: HashMap<String, usize> = failed
        .keys()
        .filter_map(|&index| reference_of(index).map(|reference| (reference, index)))
        .collect();
    let cause = |representation: usize| {
        let reached = |root: &Value| {
            reachable(root, &world.references)
                .into_iter()
                .filter(|reference| bad_references.contains_key(reference))
                .collect::<Vec<_>>()
        };
        let own = world.representations[representation]["$ref"].as_str();
        let bad: Vec<String> = reached(&world.representations[representation])
            .into_iter()
            .filter(|reference| Some(reference.as_str()) != own)
            .collect();
        // The first one that uses no other failing schema itself.
        let root = bad.iter().find(|reference| {
            let at = world
                .references
                .get(reference.as_str())
                .unwrap_or(&Value::Null);
            reached(at).iter().all(|other| other == *reference)
        });
        root.or(bad.first()).map(|reference| {
            let item = bad_references[reference];
            format!(
                "uses `{}`, which cannot be used in Rust: {}",
                world.items[item].name, failed[&item]
            )
        })
    };
    let caused: HashMap<usize, String> = failed
        .iter()
        .map(|(&index, reason)| {
            let cause = match world.items[index].kind {
                ItemKind::Schema { representation } => cause(representation),
                _ => None,
            };
            (
                index,
                cause.map_or_else(|| reason.clone(), |cause| format!("it {cause}")),
            )
        })
        .collect();
    for (&index, problems) in &mut rpc_problems {
        let ItemKind::RpcGroup { rpcs } = &world.items[index].kind else {
            continue;
        };
        for (rpc, problem) in rpcs.iter().zip(problems.iter_mut()) {
            if rpc.problem.is_some() || problem.is_none() {
                continue;
            }
            let parts = [
                ("payload", rpc.payload),
                ("success", rpc.success),
                ("error", rpc.error),
            ];
            if let Some((part, cause)) = parts.into_iter().find_map(|(part, representation)| {
                representation.and_then(|representation| cause(representation).map(|c| (part, c)))
            }) {
                *problem = Some(format!("the {part} of RPC `{}` {cause}", rpc.tag));
            }
        }
    }
    let failed = caused;

    // Each file's placeholders take their names before the generator names anything else.
    let unusable_name = |export: &Export| match export {
        Export::Unsupported {
            name, unsupported, ..
        } => match unsupported {
            Unsupported::Schema | Unsupported::HttpApi => codegen::pascal_case(name),
            Unsupported::Function | Unsupported::Value => name.clone(),
        },
        Export::Item { name, item } => rust_item_name(name, &world.items[*item].kind),
    };
    let is_unusable = |export: &Export| match export {
        Export::Unsupported { .. } => true,
        Export::Item { item, .. } => failed.contains_key(item),
    };

    // One home per reference: an exported schema's own file, or the first file that uses it.
    let mut homes: HashMap<String, (usize, String)> = HashMap::new();
    let mut used: Vec<HashSet<String>> = vec![HashSet::new(); world.files.len()];
    for (index, file) in world.files.iter().enumerate() {
        for export in file.exports.iter().filter(|export| is_unusable(export)) {
            used[index].insert(unusable_name(export));
        }
    }
    for (index, item) in world.items.iter().enumerate() {
        if failed.contains_key(&index) {
            continue;
        }
        let name = rust_item_name(&item.name, &item.kind);
        used[item.home].insert(name.clone());
        if let Some(reference) = reference_of(index) {
            homes.entry(reference).or_insert((item.home, name));
        }
    }
    let mut extra: Vec<Vec<String>> = vec![Vec::new(); world.files.len()];
    for (index, item) in world.items.iter().enumerate() {
        if failed.contains_key(&index) {
            continue;
        }
        let reached = item_representations(&item.kind).flat_map(|representation| {
            reachable(&world.representations[representation], &world.references)
        });
        for reference in reached.collect::<Vec<_>>() {
            if homes.contains_key(&reference) {
                continue;
            }
            let mut name = reference.clone();
            let mut suffix = 1;
            while used[item.home].contains(&codegen::pascal_case(&name)) {
                suffix += 1;
                name = format!("{reference}{suffix}");
            }
            used[item.home].insert(codegen::pascal_case(&name));
            extra[item.home].push(reference.clone());
            homes.insert(reference, (item.home, codegen::pascal_case(&name)));
        }
    }
    // Every reference's Rust type, by its full path: an RPC group's module names them all.
    let paths: HashMap<String, String> = homes
        .iter()
        .map(|(reference, (home, name))| {
            (reference.clone(), format!("{}::{name}", module_path(*home)))
        })
        .collect();

    let mut files = Vec::new();
    for (index, file) in world.files.iter().enumerate() {
        let package = &world.packages[file.package];
        let key = format!("{}/{}", package.name, file.file);
        let source = file
            .file
            .split('/')
            .fold(package.dir.clone(), |path, segment| path.join(segment));
        // (Rust name, representation as JSON, representation) of each type this file defines.
        let mut entries: Vec<(String, Value, Representation)> = Vec::new();
        for (item_index, item) in world.items.iter().enumerate() {
            if item.home != index || failed.contains_key(&item_index) {
                continue;
            }
            if let ItemKind::Schema { representation } = &item.kind {
                entries.push((
                    item.name.clone(),
                    world.representations[*representation].clone(),
                    representations[*representation].clone(),
                ));
            }
        }
        for reference in &extra[index] {
            let json = serde_json::json!({ "_tag": "Reference", "$ref": reference });
            entries.push((
                homes[reference].1.clone(),
                json,
                Representation::reference(reference.clone()),
            ));
        }
        // A type the generator meets first inside another one gets a name of the generator's
        // choosing, so each type comes before the types that use it.
        let order = dependency_order(&entries, &world.references);
        let names: Vec<String> = order
            .iter()
            .map(|&entry| entries[entry].0.clone())
            .collect();
        let roots: Vec<Representation> = order
            .iter()
            .map(|&entry| entries[entry].2.clone())
            .collect();
        let external: HashMap<String, String> = homes
            .iter()
            .filter(|(_, (home, _))| *home != index)
            .map(|(reference, (home, name))| {
                (reference.clone(), format!("{}::{name}", module_path(*home)))
            })
            .collect();
        document.representations = roots;
        let schemas = codegen::generate_module(&document, &names, &external).map_err(|errors| {
            let reasons: Vec<String> = errors.iter().map(ToString::to_string).collect();
            format!("cannot generate Rust for {key}: {}", reasons.join("; "))
        })?;

        let mut content = format!(
            "// Generated by rsfx from {} ({key}). Edits are overwritten.\n",
            source.display()
        );
        // Our header replaces the generator's own.
        content.push_str(schemas.strip_prefix("//").map_or(schemas.as_str(), |rest| {
            rest.split_once('\n').map_or("", |(_, rest)| rest)
        }));
        let mut exports = Vec::new();
        let mut defines = Vec::new();
        let mut groups = Vec::new();
        let mut schemas = Vec::new();
        for export in &file.exports {
            let name = export.name();
            let reason = match export {
                Export::Unsupported {
                    home,
                    unsupported,
                    detail,
                    ..
                } => Some((unsupported_reason(*unsupported, detail), file_key(*home))),
                Export::Item { item, .. } => failed
                    .get(item)
                    .map(|reason| (reason.clone(), file_key(world.items[*item].home))),
            };
            if let Some((reason, from)) = reason {
                let item = Some(unusable_name(export)).filter(|item| is_ident(item));
                if let Some(item) = &item {
                    content.push_str(&format!("\n{}", placeholder(item, &from, &reason)));
                }
                // A group that cannot cross still has its module, so naming an RPC in it fails
                // where it is named, with the group's reason.
                if let Export::Item { item: index, .. } = export
                    && let ItemKind::RpcGroup { rpcs } = &world.items[*index].kind
                {
                    groups.push(name.to_string());
                    content.push_str(&unusable_group_module(name, rpcs, &from, &reason));
                }
                exports.push(Exported {
                    name: name.to_string(),
                    item,
                    unusable: Some(reason),
                    unusable_rpcs: Vec::new(),
                });
                continue;
            }
            let Export::Item { name, item } = export else {
                unreachable!("an unsupported export has a reason");
            };
            let entry = &world.items[*item];
            let own = rust_item_name(&entry.name, &entry.kind);
            let local = rust_item_name(name, &entry.kind);
            let mut unusable_rpcs = Vec::new();
            if let ItemKind::RpcGroup { rpcs } = &entry.kind {
                groups.push(name.clone());
                for (rpc, problem) in rpcs.iter().zip(&rpc_problems[item]) {
                    if let Some(problem) = problem {
                        unusable_rpcs.push((rpc.tag.clone(), problem.clone()));
                    }
                }
            }
            if entry.home == index && entry.name == *name {
                defines.push(name.clone());
                let code = match &entry.kind {
                    ItemKind::Constant { value } => constant(name, value),
                    ItemKind::RpcGroup { rpcs } => group_source(
                        &local,
                        &module_name(name),
                        rpcs,
                        &rpc_problems[item],
                        &key,
                        &representations,
                        &mut document,
                        &paths,
                    ),
                    ItemKind::Schema { .. } => Ok(String::new()),
                };
                if let (Ok(_), ItemKind::Schema { .. }) = (&code, &entry.kind) {
                    schemas.push((name.clone(), local.clone()));
                }
                match code {
                    Ok(code) if code.is_empty() => {}
                    Ok(code) => content.push_str(&format!("\n{code}")),
                    // Never expected: each part already generated alone.
                    Err(reason) => {
                        content.push_str(&format!("\n{}", placeholder(&local, &key, &reason)));
                        if let ItemKind::RpcGroup { rpcs } = &entry.kind {
                            content.push_str(&unusable_group_module(name, rpcs, &key, &reason));
                        }
                        exports.push(Exported {
                            name: name.clone(),
                            item: Some(local),
                            unusable: Some(reason),
                            unusable_rpcs: Vec::new(),
                        });
                        continue;
                    }
                }
            } else {
                let home = module_path(entry.home);
                let alias = |own: &str, local: &str| match own == local {
                    true => String::new(),
                    false => format!(" as {local}"),
                };
                let _ = writeln!(content, "\npub use {home}::{own}{};", alias(&own, &local));
                if let ItemKind::RpcGroup { .. } = entry.kind {
                    let (own, local) = (module_name(&entry.name), module_name(name));
                    let _ = writeln!(content, "pub use {home}::{own}{};", alias(&own, &local));
                }
            }
            exports.push(Exported {
                name: name.clone(),
                item: Some(local),
                unusable: None,
                unusable_rpcs,
            });
        }
        let path = format!("{}/{}", package.name, rust_file_name(&file.file))
            .split('/')
            .fold(cache.to_path_buf(), |path, segment| path.join(segment));
        files.push(RustFile {
            key,
            source,
            path,
            module: modules[index].clone(),
            content,
            exports,
            defines,
            groups,
            schemas,
        });
    }

    let mut specifiers = Vec::new();
    for (package_index, package) in world.packages.iter().enumerate() {
        for (subpath, target) in &package.exports {
            if let Some(file) = world
                .files
                .iter()
                .position(|file| file.package == package_index && file.file == *target)
            {
                specifiers.push(Specifier {
                    package: package.name.clone(),
                    subpath: subpath.clone(),
                    file,
                });
            }
        }
    }
    let lib = lib_source(world, config, &files, &specifiers)?;
    Ok(Generated {
        files,
        specifiers,
        lib,
    })
}

/// The cache crate when nothing could be generated: every import reports `message`.
pub fn failed_lib(message: &str) -> String {
    format!(
        "#[doc(hidden)]\n#[macro_export]\nmacro_rules! __import {{\n    ($($input:tt)*) => {{ ::core::compile_error!({message:?}); }};\n}}\n"
    )
}

fn lib_source(
    world: &World,
    config: &Config,
    files: &[RustFile],
    specifiers: &[Specifier],
) -> Result<String, String> {
    let mut hidden = Tree::default();
    for file in files {
        hidden.insert(&file.module, Leaf::File(file.path.clone()))?;
    }
    let mut public = Tree::default();
    for specifier in specifiers {
        let mut path = package_module(&specifier.package);
        path.extend(subpath_module(&specifier.subpath));
        public.insert(
            &path,
            Leaf::Glob(format!(
                "crate::__files::{}",
                files[specifier.file].module.join("::")
            )),
        )?;
    }
    let mut out = String::from("#[doc(hidden)]\npub mod __files {\n");
    hidden.print(&mut out, 1);
    out.push_str("}\n");
    public.print(&mut out, 0);
    roundtrip_table(&mut out, config, files);

    out.push_str("\n#[doc(hidden)]\n#[macro_export]\nmacro_rules! __import {\n");
    let arm = |out: &mut String, head: String, body: String| {
        let _ = writeln!(
            out,
            "    ({head} $alias:ident $request:literal) => {{ {body} }};"
        );
    };
    let error = |message: &str| format!("::core::compile_error!({message:?});");
    // An RPC group brings the module of its RPCs along. A name that cannot be used in Rust
    // imports its placeholder, which fails where it is used.
    let uses = |file: &RustFile, path: &str, export: &Exported| match &export.item {
        Some(item) => {
            let mut uses = format!("use {path}::{item} as $alias;");
            if file.groups.contains(&export.name) {
                let _ = write!(uses, " use {path}::{};", module_name(&export.name));
            }
            uses
        }
        None => {
            let reason = export.unusable.as_deref().unwrap_or_default();
            error(&format!(
                "`{}` cannot be used in Rust: {reason}",
                export.name
            ))
        }
    };
    let listed = |file: &RustFile| {
        let names: Vec<&str> = file
            .exports
            .iter()
            .map(|export| export.name.as_str())
            .collect();
        match names.is_empty() {
            true => "it exports nothing".to_string(),
            false => format!("its exports are {}", names.join(", ")),
        }
    };
    for specifier in specifiers {
        let file = &files[specifier.file];
        let mut path = vec!["$crate".to_string()];
        path.extend(package_module(&specifier.package));
        path.extend(subpath_module(&specifier.subpath));
        let head = format!("spec {:?} {:?}", specifier.package, specifier.subpath);
        let path = path.join("::");
        for export in file.exports.iter().filter(|export| is_ident(&export.name)) {
            let head = format!("{head} {}", export.name);
            arm(&mut out, head, uses(file, &path, export));
        }
        let message = format!(
            "is not exported by `{}`; {}",
            specifier.text(),
            listed(file)
        );
        arm(
            &mut out,
            format!("{head} $name:ident"),
            format!(
                "::core::compile_error!(::core::concat!(\"`\", ::core::stringify!($name), \"` \", {message:?}));"
            ),
        );
    }
    for file in files {
        let (package, path_in_package) = split_key(&file.key);
        let head = format!("file {package:?} {path_in_package:?}");
        let path = format!("$crate::__files::{}", file.module.join("::"));
        for export in file.exports.iter().filter(|export| is_ident(&export.name)) {
            let head = format!("{head} {}", export.name);
            arm(&mut out, head, uses(file, &path, export));
        }
        let message = format!("is not exported by `{}`; {}", file.key, listed(file));
        arm(
            &mut out,
            format!("{head} $name:ident"),
            format!(
                "::core::compile_error!(::core::concat!(\"`\", ::core::stringify!($name), \"` \", {message:?}));"
            ),
        );
    }
    for package in &world.packages {
        if package.exports.is_empty() {
            let message = format!(
                "`{}` exports no TypeScript source, so it holds no contracts to import. Fix: import from the package that defines the schema in TypeScript",
                package.name
            );
            arm(
                &mut out,
                format!("spec {:?} $subpath:literal $name:ident", package.name),
                error(&message),
            );
        }
        let subpaths: Vec<&str> = package.exports.keys().map(String::as_str).collect();
        let before = format!("`{}` has no export `", package.name);
        let after = format!(
            "`; its exports are {}. Fix: add the subpath to `exports` in {}",
            subpaths.join(", "),
            package.dir.join("package.json").display()
        );
        arm(
            &mut out,
            format!("spec {:?} $subpath:literal $name:ident", package.name),
            format!("::core::compile_error!(::core::concat!({before:?}, $subpath, {after:?}));"),
        );
        let after = format!(
            "` is not reached by any export of `{}`, so rsfx does not generate it. Fix: import it through the package's `exports`",
            package.name
        );
        arm(
            &mut out,
            format!("file {:?} $path:literal $name:ident", package.name),
            format!("::core::compile_error!(::core::concat!(\"`\", $path, {after:?}));"),
        );
    }
    for name in &config.missing {
        let message = format!(
            "cannot find the package `{name}`: no `node_modules` above the importing crate links it, and no workspace package has that name. Fix: check the name, or install the package"
        );
        arm(
            &mut out,
            format!("spec {name:?} $subpath:literal $name:ident"),
            error(&message),
        );
    }
    // A package no build has seen yet: `import!` records it, which reruns the build script.
    let _ = writeln!(
        out,
        "    ($kind:ident $package:literal $path:literal $name:ident $alias:ident $request:literal) => {{ $crate::__import_request!({:?} $request $package); }};",
        crate::requests_file(&config.cache).display().to_string()
    );
    out.push_str("}\n");
    Ok(out)
}

/// What `rsfx::testing::roundtrip` sends through Effect: every schema Rust can use, and the
/// `rsfx-codegen` to send it with. Compiled only with rsfx-ts's `roundtrip` feature.
fn roundtrip_table(out: &mut String, config: &Config, files: &[RustFile]) {
    let codegen = crate::find_codegen(&config.packages)
        .ok()
        .map(|cli| cli.display().to_string());
    let _ = writeln!(
        out,
        "\n#[cfg(feature = \"roundtrip\")]\n#[doc(hidden)]\npub const __CODEGEN: ::core::option::Option<&str> = {codegen:?};"
    );
    out.push_str(
        "#[cfg(feature = \"roundtrip\")]\n#[doc(hidden)]\npub static __ROUNDTRIP: &[crate::roundtrip::Entry] = &[\n",
    );
    for file in files {
        let source = file.source.display().to_string();
        for (name, item) in &file.schemas {
            let path = format!("crate::__files::{}::{item}", file.module.join("::"));
            let _ = writeln!(
                out,
                "    crate::roundtrip::Entry {{ file: {source:?}, name: {name:?}, echo: crate::roundtrip::echo::<{path}>, sample: crate::roundtrip::sample::<{path}>, undefined_keys: crate::roundtrip::undefined_keys::<{path}> }},"
            );
        }
    }
    out.push_str("];\n");
}

/// `@acme/contracts/src/todos.ts` into the package and the path inside it.
fn split_key(key: &str) -> (&str, &str) {
    let skip = usize::from(key.starts_with('@'));
    let mut slashes = key.match_indices('/').skip(skip);
    match slashes.next() {
        Some((at, _)) => (&key[..at], &key[at + 1..]),
        None => (key, ""),
    }
}

enum Leaf {
    File(PathBuf),
    Glob(String),
}

#[derive(Default)]
struct Tree {
    leaf: Option<Leaf>,
    children: BTreeMap<String, Tree>,
}

impl Tree {
    fn insert(&mut self, path: &[String], leaf: Leaf) -> Result<(), String> {
        let clash = || {
            format!(
                "two TypeScript paths map to the Rust module `{}`; rename one",
                path.join("::")
            )
        };
        let mut node = self;
        for segment in path {
            if matches!(node.leaf, Some(Leaf::File(_))) {
                return Err(clash());
            }
            node = node.children.entry(segment.clone()).or_default();
        }
        if node.leaf.is_some() || (matches!(leaf, Leaf::File(_)) && !node.children.is_empty()) {
            return Err(clash());
        }
        node.leaf = Some(leaf);
        Ok(())
    }

    fn print(&self, out: &mut String, depth: usize) {
        let indent = "    ".repeat(depth);
        if let Some(Leaf::Glob(path)) = &self.leaf {
            let _ = writeln!(out, "{indent}pub use {path}::*;");
        }
        for (name, child) in &self.children {
            match &child.leaf {
                Some(Leaf::File(file)) => {
                    let path = file.display().to_string();
                    let _ = writeln!(out, "{indent}#[path = {path:?}]\n{indent}pub mod {name};");
                }
                _ => {
                    let _ = writeln!(out, "{indent}pub mod {name} {{");
                    child.print(out, depth + 1);
                    let _ = writeln!(out, "{indent}}}");
                }
            }
        }
    }
}

/// Why an export Effect cannot describe cannot be used in Rust.
fn unsupported_reason(kind: Unsupported, detail: &str) -> String {
    match kind {
        Unsupported::Schema => format!("it {}", with_filter_fix(detail)),
        Unsupported::Function => "it is a function, and functions never cross to Rust. Fix: write it in Rust, or import a schema or constant instead".into(),
        Unsupported::HttpApi => "it is an HTTP API, and HTTP APIs are not generated yet. Fix: import its schemas instead".into(),
        Unsupported::Value => format!(
            "it is {detail}; only schemas and constants (strings, numbers, booleans, and arrays and objects of them) cross to Rust"
        ),
    }
}

fn with_filter_fix(reason: &str) -> String {
    match reason.contains("uses a JavaScript filter function") {
        true => format!("{reason}{FILTER_FIX}"),
        false => reason.to_string(),
    }
}

const FILTER_FIX: &str = "; Rust cannot run it. Fix: use Effect's built-in checks (Schema.isMinLength, Schema.isPattern, ...), or give the filter a `representation` annotation";

fn join_errors(errors: &[codegen::CodegenError]) -> String {
    let reasons: Vec<String> = errors.iter().map(ToString::to_string).collect();
    reasons.join("; ")
}

/// A stand-in for something Rust cannot make, named as the real thing would be. Defining it
/// compiles, and every use of it fails with `reason`: its bound holds for no lifetime, and rustc
/// checks a higher-ranked bound only where the type is used.
fn placeholder(name: &str, from: &str, reason: &str) -> String {
    let (why, fix) = match reason.rsplit_once(". Fix: ") {
        Some((why, fix)) => (why, Some(fix)),
        None => (reason, None),
    };
    // `on_unimplemented` reads `{...}` as a parameter.
    let escape = |text: String| text.replace('{', "{{").replace('}', "}}");
    let message = escape(format!(
        "`{name}` from `{from}` cannot be used in Rust: {why}"
    ));
    let note = fix.map_or(String::new(), |fix| {
        format!(", note = {:?}", escape(format!("fix: {fix}")))
    });
    format!(
        "#[doc(hidden)]\n#[allow(non_camel_case_types)]\n#[diagnostic::on_unimplemented(message = {message:?}, label = \"used here\"{note})]\npub trait {name}CannotCross {{}}\n#[allow(non_camel_case_types)]\npub struct {name}(pub ()) where for<'a> &'a (): {name}CannotCross;\n"
    )
}

/// The module of a group that cannot cross: a placeholder for each RPC, failing with the group's
/// reason.
fn unusable_group_module(name: &str, rpcs: &[RpcItem], from: &str, reason: &str) -> String {
    let mut names: Vec<String> = rpcs.iter().filter_map(|rpc| rpc_type(&rpc.tag)).collect();
    names.sort();
    names.dedup();
    let body: Vec<String> = names
        .iter()
        .map(|rpc| placeholder(rpc, from, reason))
        .collect();
    let body = indent(&body.join("\n"));
    format!("\npub mod {} {{\n{body}}}\n", module_name(name))
}

fn indent(code: &str) -> String {
    code.lines()
        .map(|line| match line.is_empty() {
            true => "\n".to_string(),
            false => format!("    {line}\n"),
        })
        .collect()
}

/// The Rust name of an item: types in PascalCase, constants in SCREAMING_SNAKE_CASE.
fn rust_item_name(name: &str, kind: &ItemKind) -> String {
    match kind {
        ItemKind::Schema { .. } | ItemKind::RpcGroup { .. } => codegen::pascal_case(name),
        ItemKind::Constant { .. } => words(name).join("_").to_ascii_uppercase(),
    }
}

/// The representations an item generates from.
fn item_representations(kind: &ItemKind) -> impl Iterator<Item = usize> + '_ {
    let (schema, rpcs) = match kind {
        ItemKind::Schema { representation } => (Some(*representation), &[][..]),
        ItemKind::RpcGroup { rpcs } => (None, rpcs.as_slice()),
        ItemKind::Constant { .. } => (None, &[][..]),
    };
    schema.into_iter().chain(
        rpcs.iter()
            .flat_map(|rpc| [rpc.payload, rpc.success, rpc.error].into_iter().flatten()),
    )
}

// ---------------------------------------------------------------- RPC groups

/// Names a generated RPC type must not take: the generated code spells these unqualified.
const PRELUDE_TYPES: &[&str] = &[
    "Option", "Some", "None", "Result", "Ok", "Err", "Vec", "Box", "String", "Self",
];

/// An RPC's Rust type, unless its tag makes no name the generated code can use.
fn rpc_type(tag: &str) -> Option<String> {
    let name = codegen::pascal_case(tag);
    (is_ident(&name) && !PRELUDE_TYPES.contains(&name.as_str())).then_some(name)
}

/// For each RPC, why its tag gives it no Rust name of its own: no usable name, or a name another
/// RPC in the group needs too. Clashing RPCs share one placeholder, whose message names them all.
fn name_problems(rpcs: &[RpcItem]) -> Vec<Option<String>> {
    let mut needs: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, rpc) in rpcs.iter().enumerate() {
        if let Some(name) = rpc_type(&rpc.tag) {
            for name in [format!("{name}Success"), format!("{name}Error"), name] {
                needs.entry(name).or_default().push(index);
            }
        }
    }
    let mut problems: Vec<Option<String>> = rpcs
        .iter()
        .map(|rpc| match rpc_type(&rpc.tag) {
            Some(_) => None,
            None => Some(format!(
                "the RPC `{}` would be the Rust type `{}`, which Rust cannot use. Fix: rename the tag",
                rpc.tag,
                codegen::pascal_case(&rpc.tag)
            )),
        })
        .collect();
    for (name, users) in needs.into_iter().filter(|(_, users)| users.len() > 1) {
        let tags: Vec<String> = users
            .iter()
            .map(|&user| format!("`{}`", rpcs[user].tag))
            .collect();
        let problem = format!(
            "the RPCs {} all need the Rust type `{name}`. Fix: rename all but one of the tags",
            tags.join(", ")
        );
        let problem = match tags.as_slice() {
            [a, b] => format!(
                "the RPCs {a} and {b} both need the Rust type `{name}`. Fix: rename one of the tags"
            ),
            _ => problem,
        };
        for user in users {
            problems[user].get_or_insert_with(|| problem.clone());
        }
    }
    problems
}

/// Why an RPC cannot cross, if it cannot. Its parts are generated alone, with everything they
/// reach.
fn rpc_problem(
    rpc: &RpcItem,
    representations: &[Representation],
    document: &mut MultiDocument,
) -> Option<String> {
    if let Some(problem) = &rpc.problem {
        return Some(with_filter_fix(problem));
    }
    let mut names = Vec::new();
    let mut labels = Vec::new();
    let mut roots = Vec::new();
    for (part, representation) in [
        ("payload", rpc.payload),
        ("success", rpc.success),
        ("error", rpc.error),
    ] {
        if let Some(representation) = representation {
            names.push(format!("rpc_{part}"));
            labels.push(format!("the {part} of RPC `{}`", rpc.tag));
            roots.push(representations[representation].clone());
        }
    }
    document.representations = roots;
    let errors = codegen::generate(document, &names).err()?;
    let reasons: Vec<String> = errors
        .iter()
        .map(|error| {
            let root = names.iter().position(|name| {
                error.path == *name || error.path.starts_with(&format!("{name}."))
            });
            match root {
                Some(root) => match &error.path[names[root].len()..] {
                    "" => format!("{}: {}", labels[root], error.message),
                    at => format!("{} at `{}`: {}", labels[root], &at[1..], error.message),
                },
                None => error.to_string(),
            }
        })
        .collect();
    Some(reasons.join("; "))
}

/// An RPC group as Rust: a module holding each RPC's payload type, its inline success and error
/// types and its `Rpc` impl, then the group struct listing them. Schemas the group names are
/// already Rust types at `paths`. An RPC with a problem is a placeholder, and the group lists it
/// as unusable, so a server for the group never builds.
#[allow(clippy::too_many_arguments)]
fn group_source(
    name: &str,
    module: &str,
    rpcs: &[RpcItem],
    problems: &[Option<String>],
    from: &str,
    representations: &[Representation],
    document: &mut MultiDocument,
    paths: &HashMap<String, String>,
) -> Result<String, String> {
    // A part is `None` when void or never, else the index of its root among `roots`, which the
    // generator turns into a type: a named schema's own type, an item for an inline struct or
    // union, a plain Rust type for anything else. A union of tagged errors becomes an enum that
    // decodes by `_tag`, with a `From` for each error.
    let mut names = Vec::new();
    let mut roots = Vec::new();
    let mut parts = Vec::new();
    let usable: Vec<&RpcItem> = rpcs
        .iter()
        .zip(problems)
        .filter(|(_, problem)| problem.is_none())
        .map(|(rpc, _)| rpc)
        .collect();
    for rpc in &usable {
        let rpc_type = codegen::pascal_case(&rpc.tag);
        let mut part = |representation: Option<usize>, inline: String| {
            representation.map(|representation| {
                names.push(inline);
                roots.push(representations[representation].clone());
                roots.len() - 1
            })
        };
        // An inline struct or union payload is the RPC's own type; anything else is wrapped in it.
        let payload = part(rpc.payload, rpc_type.clone());
        let success = part(rpc.success, format!("{rpc_type}Success"));
        let error = part(rpc.error, format!("{rpc_type}Error"));
        parts.push((rpc_type, payload, success, error));
    }
    document.representations = roots;
    let (types, rust) =
        codegen::generate_types(document, &names, paths).map_err(|errors| join_errors(&errors))?;
    let mut items = String::new();
    let mut members = Vec::new();
    let mut unusable = Vec::new();
    let mut placeholders = HashSet::new();
    for (rpc, problem) in rpcs.iter().zip(problems) {
        if let Some(problem) = problem {
            if let Some(name) = rpc_type(&rpc.tag)
                && placeholders.insert(name.clone())
            {
                let _ = write!(items, "\n{}", placeholder(&name, from, problem));
            }
            unusable.push(format!("{:?} => {:?}", rpc.tag, problem));
        }
    }
    for (rpc, (rpc_type, payload, success, error)) in usable.into_iter().zip(parts) {
        let ty = |part: Option<usize>, empty: &str| {
            part.map_or(empty.to_string(), |at| rust[at].clone())
        };
        match payload {
            None => items.push_str(&format!(
                "\n#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ::serde::Serialize, ::serde::Deserialize)]\npub struct {rpc_type};\n"
            )),
            Some(at) if rust[at] != rpc_type => items.push_str(&format!(
                "\n#[derive(Clone, Debug, PartialEq, ::serde::Serialize, ::serde::Deserialize)]\n#[serde(transparent)]\npub struct {rpc_type}(pub {});\n",
                rust[at]
            )),
            Some(_) => {}
        }
        let kind = match rpc.stream {
            true => "Streaming",
            false => "Unary",
        };
        let _ = write!(
            items,
            "\nimpl ::rsfx_rpc::Rpc for {rpc_type} {{\n    const TAG: &'static str = {:?};\n    type Kind = ::rsfx_rpc::{kind};\n    type Success = {};\n    type Error = {};\n}}\n",
            rpc.tag,
            ty(success, "()"),
            ty(error, "::rsfx::Never"),
        );
        members.push(format!("{module}::{rpc_type}"));
    }
    // The generator's header comment is ours to replace; its `#![allow]` opens the module.
    let types = types.split_once('\n').map_or("", |(_, rest)| rest);
    let body = indent(&format!("{types}{items}"));
    let unusable = match unusable.is_empty() {
        true => String::new(),
        false => format!(" unusable {{ {} }}", unusable.join(", ")),
    };
    let members = match members.is_empty() {
        true => "{}".to_string(),
        false => format!("{{ {} }}", members.join(", ")),
    };
    Ok(format!(
        "pub mod {module} {{\n{body}}}\n\n::rsfx_rpc::rpc_group!(pub struct {name} {members}{unusable});\n"
    ))
}

/// Indices of `entries`, each after the entries its representation reaches.
fn dependency_order(
    entries: &[(String, Value, Representation)],
    references: &serde_json::Map<String, Value>,
) -> Vec<usize> {
    let defines: HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, (_, json, _))| {
            json["$ref"].as_str().map(|reference| (reference, index))
        })
        .collect();
    let mut done = vec![false; entries.len()];
    let mut order = Vec::new();
    // Depth-first, children first. `done` is set on entry, so a cycle stops instead of looping.
    fn visit(
        index: usize,
        entries: &[(String, Value, Representation)],
        references: &serde_json::Map<String, Value>,
        defines: &HashMap<&str, usize>,
        done: &mut [bool],
        order: &mut Vec<usize>,
    ) {
        if done[index] {
            return;
        }
        done[index] = true;
        let json = &entries[index].1;
        let start = json["$ref"]
            .as_str()
            .and_then(|reference| references.get(reference))
            .unwrap_or(json);
        for reference in reachable(start, references) {
            if let Some(&dependency) = defines.get(reference.as_str()) {
                visit(dependency, entries, references, defines, done, order);
            }
        }
        order.push(index);
    }
    for index in 0..entries.len() {
        visit(index, entries, references, &defines, &mut done, &mut order);
    }
    order
}

/// The names of every reference a representation reaches, following references.
fn reachable(root: &Value, references: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut seen = Vec::new();
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                if let (Some(Value::String(tag)), Some(Value::String(reference))) =
                    (map.get("_tag"), map.get("$ref"))
                    && tag == "Reference"
                    && !seen.contains(reference)
                {
                    seen.push(reference.clone());
                    if let Some(target) = references.get(reference) {
                        stack.push(target);
                    }
                }
                stack.extend(map.values());
            }
            Value::Array(values) => stack.extend(values),
            _ => {}
        }
    }
    seen
}

// ---------------------------------------------------------------- constants

#[derive(Clone, PartialEq)]
enum ConstType {
    Str,
    Bool,
    Int,
    Float,
    Slice(Box<ConstType>),
    Struct(String, Vec<(String, ConstType)>),
}

/// A `pub const` for a TypeScript constant, with a struct for each object in it.
fn constant(name: &str, value: &Value) -> Result<String, String> {
    let mut structs = Vec::new();
    let pascal = words(name)
        .iter()
        .map(|word| capitalize(&word.to_ascii_lowercase()))
        .collect::<String>();
    let ty = const_type(value, &pascal, &mut structs)
        .map_err(|reason| format!("it is a constant Rust cannot type: {reason}"))?;
    let mut out = String::new();
    for (struct_name, fields) in &structs {
        let _ = writeln!(
            out,
            "#[derive(Clone, Copy, Debug, PartialEq)]\npub struct {struct_name} {{"
        );
        for (field, ty) in fields {
            let _ = writeln!(out, "    pub {field}: {},", type_text(ty));
        }
        out.push_str("}\n\n");
    }
    let _ = writeln!(
        out,
        "pub const {}: {} = {};",
        words(name).join("_").to_ascii_uppercase(),
        type_text(&ty),
        const_expr(value, &ty)
    );
    Ok(out)
}

fn const_type(
    value: &Value,
    hint: &str,
    structs: &mut Vec<(String, Vec<(String, ConstType)>)>,
) -> Result<ConstType, String> {
    Ok(match value {
        Value::String(_) => ConstType::Str,
        Value::Bool(_) => ConstType::Bool,
        Value::Number(number)
            if number
                .as_i64()
                .is_some_and(|n| n.unsigned_abs() <= (1 << 53)) =>
        {
            ConstType::Int
        }
        Value::Number(_) => ConstType::Float,
        Value::Null => return Err("`null` has no Rust constant".into()),
        Value::Array(values) => {
            let mut element: Option<ConstType> = None;
            for value in values {
                let next = const_type(value, &format!("{hint}Item"), structs)?;
                element = Some(match element {
                    None => next,
                    Some(previous) if previous == next => previous,
                    Some(ConstType::Int) if next == ConstType::Float => ConstType::Float,
                    Some(ConstType::Float) if next == ConstType::Int => ConstType::Float,
                    Some(_) => return Err("an array mixes values of different types".into()),
                });
            }
            ConstType::Slice(Box::new(
                element.ok_or("an empty array has no element type")?,
            ))
        }
        Value::Object(map) => {
            let mut fields = Vec::new();
            for (key, value) in map {
                let field = words(key).join("_").to_ascii_lowercase();
                if !is_ident(&field) || fields.iter().any(|(name, _)| *name == field) {
                    return Err(format!("the key `{key}` has no Rust field name"));
                }
                let pascal: String = words(key)
                    .iter()
                    .map(|word| capitalize(&word.to_ascii_lowercase()))
                    .collect();
                fields.push((
                    field,
                    const_type(value, &format!("{hint}{pascal}"), structs)?,
                ));
            }
            if let Some((name, _)) = structs.iter().find(|(_, existing)| *existing == fields) {
                return Ok(ConstType::Struct(name.clone(), fields));
            }
            let name = hint.to_string();
            structs.push((name.clone(), fields.clone()));
            ConstType::Struct(name, fields)
        }
    })
}

fn type_text(ty: &ConstType) -> String {
    match ty {
        ConstType::Str => "&'static str".into(),
        ConstType::Bool => "bool".into(),
        ConstType::Int => "i64".into(),
        ConstType::Float => "f64".into(),
        ConstType::Slice(element) => format!("&'static [{}]", type_text(element)),
        ConstType::Struct(name, _) => name.clone(),
    }
}

fn const_expr(value: &Value, ty: &ConstType) -> String {
    match (value, ty) {
        (Value::String(text), _) => format!("{text:?}"),
        (Value::Bool(flag), _) => flag.to_string(),
        (Value::Number(number), ConstType::Float) => {
            format!("{:?}", number.as_f64().unwrap_or_default())
        }
        (Value::Number(number), _) => number.to_string(),
        (Value::Array(values), ConstType::Slice(element)) => {
            let items: Vec<String> = values
                .iter()
                .map(|value| const_expr(value, element))
                .collect();
            format!("&[{}]", items.join(", "))
        }
        (Value::Object(map), ConstType::Struct(name, fields)) => {
            let items: Vec<String> = map
                .values()
                .zip(fields)
                .map(|(value, (field, ty))| format!("{field}: {}", const_expr(value, ty)))
                .collect();
            format!("{name} {{ {} }}", items.join(", "))
        }
        _ => unreachable!("const_type typed this value"),
    }
}

// ---------------------------------------------------------------- names

/// `@acme/contracts` and `src/todos.ts` into the module path under `__files`.
fn file_module(package: &str, file: &str) -> Vec<String> {
    let mut path = package_module(package);
    let without_extension = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    path.extend(without_extension.split('/').map(module_name));
    path
}

fn package_module(package: &str) -> Vec<String> {
    package
        .trim_start_matches('@')
        .split('/')
        .map(module_name)
        .collect()
}

fn subpath_module(subpath: &str) -> Vec<String> {
    subpath
        .trim_start_matches('.')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| module_name(segment.rsplit_once('.').map_or(segment, |(stem, _)| stem)))
        .collect()
}

fn rust_file_name(file: &str) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    format!("{stem}.rs")
}

/// A snake_case module name for a path segment, valid as a Rust identifier.
fn module_name(segment: &str) -> String {
    let name = words(segment).join("_").to_ascii_lowercase();
    let name = match name.chars().next() {
        None => "_".to_string(),
        Some(first) if first.is_ascii_digit() => format!("_{name}"),
        Some(_) => name,
    };
    match name.as_str() {
        "crate" | "self" | "super" => format!("{name}_"),
        _ if KEYWORDS.contains(&name.as_str()) => format!("r#{name}"),
        _ => name,
    }
}

/// Splits `displayName`, `HTTPServer`, `user-id` and `TODO_MAX` into words.
fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    for (index, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        let previous = index.checked_sub(1).map(|at| chars[at]);
        let next = chars.get(index + 1);
        let boundary = c.is_ascii_uppercase()
            && previous.is_some_and(|p| {
                p.is_ascii_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase()))
            });
        if boundary && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        current.push(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

/// A name `import!` can spell: a plain Rust identifier.
pub fn is_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&name)
        && name != "_"
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_names_are_snake_case_identifiers() {
        assert_eq!(
            file_module("@acme/contracts", "src/orchestrationV2.ts"),
            ["acme", "contracts", "src", "orchestration_v2"]
        );
        assert_eq!(package_module("my-pkg"), ["my_pkg"]);
        assert_eq!(subpath_module("./todos/type"), ["todos", "r#type"]);
        assert_eq!(subpath_module("."), Vec::<String>::new());
        assert_eq!(
            split_key("@acme/contracts/src/todos.ts"),
            ("@acme/contracts", "src/todos.ts")
        );
        assert_eq!(
            split_key("contracts/src/todos.ts"),
            ("contracts", "src/todos.ts")
        );
    }

    #[test]
    fn only_rpcs_that_clash_lose_their_names() {
        let rpc = |tag: &str| RpcItem {
            tag: tag.into(),
            stream: false,
            payload: None,
            success: None,
            error: None,
            problem: None,
        };
        let clash = "the RPCs `todos.get` and `todos_get` both need the Rust type `TodosGet`. Fix: rename one of the tags";
        assert_eq!(
            name_problems(&[rpc("todos.get"), rpc("todos.list"), rpc("todos_get"), rpc("Vec")]),
            [
                Some(clash.to_string()),
                None,
                Some(clash.to_string()),
                Some("the RPC `Vec` would be the Rust type `Vec`, which Rust cannot use. Fix: rename the tag".to_string()),
            ]
        );
    }

    #[test]
    fn constants_become_typed_rust_constants() {
        let value =
            serde_json::json!({ "titleMax": 120, "ratio": 1.5, "priorities": ["low", "high"] });
        assert_eq!(
            constant("TodoLimits", &value).unwrap(),
            "#[derive(Clone, Copy, Debug, PartialEq)]\npub struct TodoLimits {\n    pub title_max: i64,\n    pub ratio: f64,\n    pub priorities: &'static [&'static str],\n}\n\npub const TODO_LIMITS: TodoLimits = TodoLimits { title_max: 120, ratio: 1.5, priorities: &[\"low\", \"high\"] };\n"
        );
        assert_eq!(
            constant("MAX", &serde_json::json!([1, 2.5])).unwrap(),
            "pub const MAX: &'static [f64] = &[1.0, 2.5];\n"
        );
        assert!(
            constant("Mixed", &serde_json::json!([1, "a"]))
                .unwrap_err()
                .contains("mixes")
        );
    }
}

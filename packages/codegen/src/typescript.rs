//! The Rust half of TypeScript importing a crate: finds every type the crate exports with
//! `#[derive(Schema)]` by reading its source, since Rust cannot list them, and writes the program
//! that prints their schemas. `@rsfx/codegen` builds that program, with [`generator_script`] as its
//! build script, and turns what it prints into a TypeScript package.
//!
//! A type counts when a public path reaches it from the crate root, through `pub mod` and
//! `pub use`, as rustc would see it, with `cfg` read for the crate's features and the build's
//! target. What the source alone cannot show (macro-made items) the generated program's compile
//! catches.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use syn::{Item, UseTree, Visibility};

/// The crate's exported schema types, and the public modules that hold them.
#[derive(Debug, Default)]
pub struct Exports {
    /// Each type once, by the name the program prints it under, with a public path to it.
    pub types: BTreeMap<String, String>,
    /// Each public module by its path from the root (`""`, `"icons"`, `"a/b"`), with the names it
    /// exports and the type each one is.
    pub modules: BTreeMap<String, BTreeMap<String, String>>,
    /// Types with `#[derive(Schema)]` that TypeScript cannot have, each with the reason.
    pub skipped: Vec<String>,
    /// Every module file read, so a `#[path]` outside the crate's folder is watched too.
    pub files: Vec<String>,
}

/// The build script of the program `@rsfx/codegen` writes for a crate: reads the crate whose root
/// file is `root`, built with `features`, and writes `OUT_DIR/main.rs`, which prints the crate's
/// exports.
pub fn generator_script(root: &str, krate: &str, features: &[&str]) {
    let features = features.iter().map(|feature| feature.to_string()).collect();
    let exports = scan(Path::new(root), features).unwrap_or_else(|error| panic!("rsfx: {error}"));
    for skipped in &exports.skipped {
        println!("cargo:warning=rsfx: {skipped}");
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    std::fs::write(out_dir.join("main.rs"), main_rs(&exports, krate))
        .expect("cannot write to OUT_DIR");
}

/// Reads the crate whose root file is `root`, with `features` on.
pub fn scan(root: &Path, features: HashSet<String>) -> Result<Exports, String> {
    let mut crate_ = Crate {
        features,
        ..Crate::default()
    };
    let child_dir = root.parent().unwrap_or(Path::new(".")).to_path_buf();
    crate_.load_file(root, None, child_dir)?;
    Ok(crate_.exports())
}

fn main_rs(exports: &Exports, krate: &str) -> String {
    let mut code = String::from("fn main() {\n    let export = ::rsfx::schema::Export::new()");
    for (name, path) in &exports.types {
        code.push_str(&format!(
            "\n        .schema_at::<::{krate}::{path}>({name:?}, {path:?})"
        ));
    }
    let modules = serde_json::to_string(&exports.modules).expect("names serialize");
    let files = serde_json::to_string(&exports.files).expect("paths serialize");
    code.push_str(&format!(
        ";\n    println!(\"{{}}\", export.to_json());\n    println!(\"{{}}\", {modules:?});\n    println!(\"{{}}\", {files:?});\n}}\n"
    ));
    code
}

#[derive(Default)]
struct Crate {
    modules: Vec<Module>,
    types: Vec<Type>,
    features: HashSet<String>,
    files: Vec<String>,
}

struct Module {
    parent: Option<usize>,
    names: Vec<(String, Name)>,
    globs: Vec<(bool, Vec<String>)>,
}

struct Type {
    name: String,
    schema: bool,
    generic: bool,
}

enum Name {
    Type { public: bool, id: usize },
    Module { public: bool, id: usize },
    Use { public: bool, path: Vec<String> },
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Type(usize),
    Module(usize),
}

impl Crate {
    fn load_file(
        &mut self,
        file: &Path,
        parent: Option<usize>,
        child_dir: PathBuf,
    ) -> Result<usize, String> {
        let text = std::fs::read_to_string(file)
            .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        let syntax = syn::parse_file(&text)
            .map_err(|error| format!("cannot parse {}: {error}", file.display()))?;
        println!("cargo:rerun-if-changed={}", file.display());
        self.files.push(file.display().to_string());
        let id = self.new_module(parent);
        self.load_items(
            id,
            &syntax.items,
            &child_dir,
            file.parent().unwrap_or(Path::new(".")),
        )?;
        Ok(id)
    }

    fn new_module(&mut self, parent: Option<usize>) -> usize {
        self.modules.push(Module {
            parent,
            names: Vec::new(),
            globs: Vec::new(),
        });
        self.modules.len() - 1
    }

    fn load_items(
        &mut self,
        module: usize,
        items: &[Item],
        child_dir: &Path,
        file_dir: &Path,
    ) -> Result<(), String> {
        for item in items {
            let attrs = match item {
                Item::Struct(item) => &item.attrs,
                Item::Enum(item) => &item.attrs,
                Item::Mod(item) => &item.attrs,
                Item::Use(item) => &item.attrs,
                _ => continue,
            };
            if !self.enabled(attrs) {
                continue;
            }
            match item {
                Item::Struct(item) => {
                    let generic = item.generics.type_params().next().is_some()
                        || item.generics.const_params().next().is_some();
                    self.add_type(module, &item.ident, &item.vis, &item.attrs, generic);
                }
                Item::Enum(item) => {
                    let generic = item.generics.type_params().next().is_some()
                        || item.generics.const_params().next().is_some();
                    self.add_type(module, &item.ident, &item.vis, &item.attrs, generic);
                }
                Item::Mod(item) => {
                    let name = item.ident.to_string();
                    let id = match &item.content {
                        // A `#[path]` inside it is relative to its own folder, as rustc reads it.
                        Some((_, items)) => {
                            let id = self.new_module(Some(module));
                            let dir = child_dir.join(&name);
                            self.load_items(id, items, &dir, &dir)?;
                            id
                        }
                        None => {
                            let (file, dir) = match path_attribute(&item.attrs) {
                                Some(path) => {
                                    let file = file_dir.join(path);
                                    let dir = file.parent().unwrap_or(file_dir).to_path_buf();
                                    (file, dir)
                                }
                                None => {
                                    let flat = child_dir.join(format!("{name}.rs"));
                                    let nested = child_dir.join(&name).join("mod.rs");
                                    let file = if flat.is_file() { flat } else { nested };
                                    (file, child_dir.join(&name))
                                }
                            };
                            self.load_file(&file, Some(module), dir)?
                        }
                    };
                    let public = is_public(&item.vis);
                    self.modules[module]
                        .names
                        .push((name, Name::Module { public, id }));
                }
                Item::Use(item) if item.leading_colon.is_none() => {
                    let public = is_public(&item.vis);
                    let mut uses = Vec::new();
                    flatten_use(&item.tree, Vec::new(), &mut uses);
                    for (path, alias) in uses {
                        match alias {
                            Some(alias) => self.modules[module]
                                .names
                                .push((alias, Name::Use { public, path })),
                            None => self.modules[module].globs.push((public, path)),
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn add_type(
        &mut self,
        module: usize,
        ident: &syn::Ident,
        vis: &Visibility,
        attrs: &[syn::Attribute],
        generic: bool,
    ) {
        let name = ident.to_string();
        self.types.push(Type {
            name: name.clone(),
            schema: derives_schema(attrs),
            generic,
        });
        let id = self.types.len() - 1;
        let public = is_public(vis);
        self.modules[module]
            .names
            .push((name, Name::Type { public, id }));
    }

    /// Whether every `#[cfg(...)]` on an item holds in the generated program's build.
    fn enabled(&self, attrs: &[syn::Attribute]) -> bool {
        attrs
            .iter()
            .filter(|attr| attr.path().is_ident("cfg"))
            .all(|attr| {
                attr.parse_args::<syn::Meta>()
                    .map_or(true, |cfg| self.holds(&cfg))
            })
    }

    /// A `cfg` predicate, with the features the crate is built with and the target cargo gives a
    /// build script (`CARGO_CFG_*`). `test` and `doc` never hold.
    fn holds(&self, cfg: &syn::Meta) -> bool {
        match cfg {
            syn::Meta::Path(path) => {
                let name = path
                    .get_ident()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                !matches!(name.as_str(), "test" | "doc")
                    && std::env::var_os(format!("CARGO_CFG_{}", name.to_uppercase())).is_some()
            }
            syn::Meta::NameValue(pair) => {
                let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(value),
                    ..
                }) = &pair.value
                else {
                    return true;
                };
                let key = pair
                    .path
                    .get_ident()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                if key == "feature" {
                    return self.features.contains(&value.value());
                }
                std::env::var(format!("CARGO_CFG_{}", key.to_uppercase()))
                    .is_ok_and(|values| values.split(',').any(|item| item == value.value()))
            }
            syn::Meta::List(list) => {
                let Ok(inner) = list.parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                ) else {
                    return true;
                };
                if list.path.is_ident("all") {
                    inner.iter().all(|cfg| self.holds(cfg))
                } else if list.path.is_ident("any") {
                    inner.iter().any(|cfg| self.holds(cfg))
                } else if list.path.is_ident("not") {
                    !inner.iter().all(|cfg| self.holds(cfg))
                } else {
                    true
                }
            }
        }
    }

    /// What `path`, written in `module`, names. `active` holds the lookups under way, so a cycle
    /// of glob imports ends instead of searching itself again.
    fn resolve(
        &self,
        module: usize,
        path: &[String],
        active: &mut Vec<(usize, String)>,
    ) -> Option<Target> {
        let (first, rest) = path.split_first()?;
        let mut target = match first.as_str() {
            "crate" => Target::Module(0),
            "self" => Target::Module(module),
            "super" => Target::Module(self.modules[module].parent?),
            name => self.lookup(module, name, active)?,
        };
        for segment in rest {
            target = match (target, segment.as_str()) {
                (Target::Module(id), "super") => Target::Module(self.modules[id].parent?),
                (Target::Module(id), name) => self.lookup(id, name, active)?,
                (Target::Type(_), _) => return None,
            };
        }
        Some(target)
    }

    /// What `name` is inside `module`: an item, a module, or what a `use` there brings in.
    fn lookup(
        &self,
        module: usize,
        name: &str,
        active: &mut Vec<(usize, String)>,
    ) -> Option<Target> {
        let key = (module, name.to_string());
        if active.contains(&key) {
            return None;
        }
        active.push(key);
        let found = self.lookup_once(module, name, active);
        active.pop();
        found
    }

    fn lookup_once(
        &self,
        module: usize,
        name: &str,
        active: &mut Vec<(usize, String)>,
    ) -> Option<Target> {
        let mut explicit = false;
        for (own, entry) in &self.modules[module].names {
            if own != name {
                continue;
            }
            explicit = true;
            let found = match entry {
                Name::Type { id, .. } => Some(Target::Type(*id)),
                Name::Module { id, .. } => Some(Target::Module(*id)),
                Name::Use { path, .. } => self.resolve(module, path, active),
            };
            if found.is_some() {
                return found;
            }
        }
        if explicit {
            return None;
        }
        let mut found = None;
        for (_, path) in &self.modules[module].globs {
            let Some(Target::Module(id)) = self.resolve(module, path, active) else {
                continue;
            };
            match (found, self.lookup(id, name, active)) {
                (_, None) => {}
                (None, target) => found = target,
                (Some(one), Some(other)) if one != other => return None,
                _ => {}
            }
        }
        found
    }

    /// The names `module` exports, with what each one is. A name the module binds itself, even
    /// privately, shadows a glob's, and one two globs bring in as different items is ambiguous.
    /// `within` holds the modules whose globs led here, so only a cycle stops the walk: a module
    /// two globs reach is read for each.
    fn public_names(&self, module: usize, within: &mut Vec<usize>) -> Vec<(String, Target)> {
        if within.contains(&module) {
            return Vec::new();
        }
        within.push(module);
        let mut names = Vec::new();
        for (name, entry) in &self.modules[module].names {
            let target = match entry {
                Name::Type { public: true, id } => Some(Target::Type(*id)),
                Name::Module { public: true, id } => Some(Target::Module(*id)),
                Name::Use { public: true, path } => self.resolve(module, path, &mut Vec::new()),
                _ => None,
            };
            names.extend(target.map(|target| (name.clone(), target)));
        }
        let mut globbed: BTreeMap<String, Option<Target>> = BTreeMap::new();
        for (public, path) in &self.modules[module].globs {
            let resolved = self.resolve(module, path, &mut Vec::new());
            if let (true, Some(Target::Module(id))) = (public, resolved) {
                for (name, target) in self.public_names(id, within) {
                    let entry = globbed.entry(name).or_insert(Some(target));
                    if *entry != Some(target) {
                        *entry = None;
                    }
                }
            }
        }
        let bound = |name: &str| {
            self.modules[module]
                .names
                .iter()
                .any(|(own, _)| own == name)
        };
        for (name, target) in globbed {
            if let (Some(target), false) = (target, bound(&name)) {
                names.push((name, target));
            }
        }
        within.pop();
        names
    }

    /// Walks the public modules from the root, shortest paths first. A module reached again
    /// under another name (`pub use a as b`) is a subpath again, but never inside itself.
    fn exports(&self) -> Exports {
        let mut exports = Exports {
            files: self.files.clone(),
            ..Exports::default()
        };
        let mut paths: BTreeMap<usize, String> = BTreeMap::new();
        let mut queue = VecDeque::from([(0, Vec::<String>::new(), vec![0])]);
        let mut found: Vec<(Vec<String>, String, usize)> = Vec::new();
        while let Some((module, path, within)) = queue.pop_front() {
            for (name, target) in self.public_names(module, &mut Vec::new()) {
                match target {
                    Target::Module(id) if !within.contains(&id) => {
                        let mut child = path.clone();
                        child.push(name);
                        let mut inside = within.clone();
                        inside.push(id);
                        queue.push_back((id, child, inside));
                    }
                    Target::Type(id) => {
                        let rust_path = path.iter().chain([&name]).cloned().collect::<Vec<_>>();
                        paths.entry(id).or_insert_with(|| rust_path.join("::"));
                        found.push((path.clone(), name, id));
                    }
                    Target::Module(_) => {}
                }
            }
        }
        let exported: Vec<(usize, &String)> = paths
            .iter()
            .filter(|(id, _)| self.types[**id].schema)
            .map(|(id, path)| (*id, path))
            .collect();
        let mut keys = BTreeMap::new();
        let mut taken = BTreeSet::new();
        for (id, path) in exported {
            let type_ = &self.types[id];
            if type_.generic {
                exports.skipped.push(format!(
                    "`{path}` is generic, so TypeScript gets no schema for it. Fix: derive \
                     `Schema` on a non-generic type that holds it"
                ));
                continue;
            }
            let shared = self
                .types
                .iter()
                .filter(|other| other.schema && other.name == type_.name)
                .count()
                > 1;
            // Each key is already the TypeScript identifier `toTypeScript` makes of it, so no two
            // can become the same one there.
            let base = identifier(&match shared {
                true => path.replace("::", "_"),
                false => type_.name.clone(),
            });
            let key = (1..)
                .map(|n| match n {
                    1 => base.clone(),
                    n => format!("{base}_{n}"),
                })
                .find(|key| !taken.contains(key))
                .expect("some suffix is free");
            taken.insert(key.clone());
            exports.types.insert(key.clone(), path.clone());
            keys.insert(id, key);
        }
        for (path, name, id) in found {
            if let Some(key) = keys.get(&id) {
                exports
                    .modules
                    .entry(path.join("/"))
                    .or_default()
                    .insert(name, key.clone());
            }
        }
        exports
    }
}

/// `identifier` in document.ts: the TypeScript name `toTypeScript` gives a schema's key.
fn identifier(name: &str) -> String {
    let words = name
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .filter(|word| !word.is_empty());
    let mut joined = String::new();
    for (index, word) in words.enumerate() {
        let mut chars = word.chars();
        match (index, chars.next()) {
            (0, _) => joined.push_str(word),
            (_, Some(first)) => {
                joined.push(first.to_ascii_uppercase());
                joined.push_str(chars.as_str());
            }
            (_, None) => {}
        }
    }
    match joined.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$') {
        true => joined,
        false => format!("_{joined}"),
    }
}

/// Every path a `use` tree imports, each with the name it binds, or with `None` for a glob.
fn flatten_use(tree: &UseTree, prefix: Vec<String>, out: &mut Vec<(Vec<String>, Option<String>)>) {
    match tree {
        UseTree::Path(path) => {
            let mut prefix = prefix;
            prefix.push(path.ident.to_string());
            flatten_use(&path.tree, prefix, out);
        }
        UseTree::Name(name) if name.ident == "self" => {
            let alias = prefix.last().cloned();
            out.push((prefix, alias));
        }
        UseTree::Name(name) => {
            let mut path = prefix;
            path.push(name.ident.to_string());
            let alias = Some(name.ident.to_string());
            out.push((path, alias));
        }
        UseTree::Rename(rename) => {
            let mut path = prefix;
            path.push(rename.ident.to_string());
            if rename.rename != "_" {
                out.push((path, Some(rename.rename.to_string())));
            }
        }
        UseTree::Glob(_) => out.push((prefix, None)),
        UseTree::Group(group) => {
            for tree in &group.items {
                flatten_use(tree, prefix.clone(), out);
            }
        }
    }
}

fn is_public(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}

/// Whether `#[derive(...)]` lists `Schema`, by any path.
fn derives_schema(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .filter_map(|attr| {
            attr.parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            )
            .ok()
        })
        .flatten()
        .any(|path| {
            path.segments
                .last()
                .is_some_and(|last| last.ident == "Schema")
        })
}

fn path_attribute(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(meta) if meta.path.is_ident("path") => match &meta.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(path),
                ..
            }) => Some(path.value()),
            _ => None,
        },
        _ => None,
    })
}

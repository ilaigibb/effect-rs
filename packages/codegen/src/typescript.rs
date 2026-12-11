//! The Rust half of TypeScript importing a crate: finds every type the crate exports with
//! `#[derive(Schema)]` by reading its source, since Rust cannot list them, and writes the program
//! that prints their schemas. `@rsfx/codegen` builds that program, with [`generator_script`] as its
//! build script, and turns what it prints into a TypeScript package.
//!
//! A type counts when a public path reaches it from the crate root, through `pub mod` and
//! `pub use`, as rustc would see it. What the source alone cannot show (macro-made items, `cfg`)
//! the generated program's compile catches.

use std::collections::{BTreeMap, HashSet, VecDeque};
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
}

/// The build script of the program `@rsfx/codegen` writes for a crate: reads the crate whose root
/// file is `root` and writes `OUT_DIR/main.rs`, which prints the crate's exports.
pub fn generator_script(root: &str, krate: &str) {
    let exports = scan(Path::new(root)).unwrap_or_else(|error| panic!("rsfx: {error}"));
    for skipped in &exports.skipped {
        println!("cargo:warning=rsfx: {skipped}");
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    std::fs::write(out_dir.join("main.rs"), main_rs(&exports, krate))
        .expect("cannot write to OUT_DIR");
}

/// Reads the crate whose root file is `root`.
pub fn scan(root: &Path) -> Result<Exports, String> {
    let mut crate_ = Crate::default();
    let child_dir = root.parent().unwrap_or(Path::new(".")).to_path_buf();
    crate_.load_file(root, None, child_dir)?;
    Ok(crate_.exports())
}

fn main_rs(exports: &Exports, krate: &str) -> String {
    let mut code = String::from("fn main() {\n    let export = ::rsfx::schema::Export::new()");
    for (name, path) in &exports.types {
        code.push_str(&format!("\n        .schema::<::{krate}::{path}>({name:?})"));
    }
    let modules = serde_json::to_string(&exports.modules).expect("names serialize");
    code.push_str(&format!(
        ";\n    println!(\"{{}}\", export.to_json());\n    println!(\"{{}}\", {modules:?});\n}}\n"
    ));
    code
}

#[derive(Default)]
struct Crate {
    modules: Vec<Module>,
    types: Vec<Type>,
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
            match item {
                Item::Struct(item) if !is_test(&item.attrs) => {
                    let generic = item.generics.type_params().next().is_some()
                        || item.generics.const_params().next().is_some();
                    self.add_type(module, &item.ident, &item.vis, &item.attrs, generic);
                }
                Item::Enum(item) if !is_test(&item.attrs) => {
                    let generic = item.generics.type_params().next().is_some()
                        || item.generics.const_params().next().is_some();
                    self.add_type(module, &item.ident, &item.vis, &item.attrs, generic);
                }
                Item::Mod(item) if !is_test(&item.attrs) => {
                    let name = item.ident.to_string();
                    let id = match &item.content {
                        Some((_, items)) => {
                            let id = self.new_module(Some(module));
                            self.load_items(id, items, &child_dir.join(&name), file_dir)?;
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
                Item::Use(item) if !is_test(&item.attrs) && item.leading_colon.is_none() => {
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

    /// What `path`, written in `module`, names.
    fn resolve(&self, module: usize, path: &[String], depth: usize) -> Option<Target> {
        if depth > 32 {
            return None;
        }
        let (first, rest) = path.split_first()?;
        let mut target = match first.as_str() {
            "crate" => Target::Module(0),
            "self" => Target::Module(module),
            "super" => Target::Module(self.modules[module].parent?),
            name => self.lookup(module, name, depth + 1)?,
        };
        for segment in rest {
            target = match (target, segment.as_str()) {
                (Target::Module(id), "super") => Target::Module(self.modules[id].parent?),
                (Target::Module(id), name) => self.lookup(id, name, depth + 1)?,
                (Target::Type(_), _) => return None,
            };
        }
        Some(target)
    }

    /// What `name` is inside `module`: an item, a module, or what a `use` there brings in.
    fn lookup(&self, module: usize, name: &str, depth: usize) -> Option<Target> {
        for (own, entry) in &self.modules[module].names {
            if own != name {
                continue;
            }
            let found = match entry {
                Name::Type { id, .. } => Some(Target::Type(*id)),
                Name::Module { id, .. } => Some(Target::Module(*id)),
                Name::Use { path, .. } => self.resolve(module, path, depth + 1),
            };
            if found.is_some() {
                return found;
            }
        }
        self.modules[module].globs.iter().find_map(|(_, path)| {
            match self.resolve(module, path, depth + 1)? {
                Target::Module(id) if id != module => self.lookup(id, name, depth + 1),
                _ => None,
            }
        })
    }

    /// The names `module` exports, with what each one is.
    fn public_names(&self, module: usize, seen: &mut HashSet<usize>) -> Vec<(String, Target)> {
        if !seen.insert(module) {
            return Vec::new();
        }
        let mut names = Vec::new();
        for (name, entry) in &self.modules[module].names {
            let target = match entry {
                Name::Type { public: true, id } => Some(Target::Type(*id)),
                Name::Module { public: true, id } => Some(Target::Module(*id)),
                Name::Use { public: true, path } => self.resolve(module, path, 0),
                _ => None,
            };
            names.extend(target.map(|target| (name.clone(), target)));
        }
        for (public, path) in &self.modules[module].globs {
            if let (true, Some(Target::Module(id))) = (public, self.resolve(module, path, 0)) {
                for found in self.public_names(id, seen) {
                    if !names.iter().any(|(name, _)| *name == found.0) {
                        names.push(found);
                    }
                }
            }
        }
        names
    }

    /// Walks the public modules from the root, shortest paths first.
    fn exports(&self) -> Exports {
        let mut exports = Exports::default();
        let mut paths: BTreeMap<usize, String> = BTreeMap::new();
        let mut visited = HashSet::from([0]);
        let mut queue = VecDeque::from([(0, Vec::<String>::new())]);
        let mut found: Vec<(Vec<String>, String, usize)> = Vec::new();
        while let Some((module, path)) = queue.pop_front() {
            for (name, target) in self.public_names(module, &mut HashSet::new()) {
                match target {
                    Target::Module(id) if visited.insert(id) => {
                        let mut child = path.clone();
                        child.push(name);
                        queue.push_back((id, child));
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
        let mut keys = BTreeMap::new();
        for (&id, path) in &paths {
            let type_ = &self.types[id];
            if !type_.schema {
                continue;
            }
            if type_.generic {
                exports.skipped.push(format!(
                    "`{path}` is generic, so TypeScript gets no schema for it. Fix: derive \
                     `Schema` on a non-generic type that holds it"
                ));
                continue;
            }
            let unique = self
                .types
                .iter()
                .filter(|other| other.schema && other.name == type_.name)
                .count()
                == 1;
            let key = if unique {
                type_.name.clone()
            } else {
                path.clone()
            };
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

/// `#[cfg(test)]`, which a normal build leaves out.
fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Ident>()
                .is_ok_and(|ident| ident == "test")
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

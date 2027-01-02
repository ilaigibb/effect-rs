//! Turns a [`World`] into the cache: one Rust file per TypeScript file, and the `rsfx` crate's
//! module tree with the `__import!` macro that `rsfx::import!` expands to.
//!
//! Every schema, constant and RPC group has one home file, so it is one Rust item: other files
//! re-export it, and a schema used inside another one names the home's type instead of copying it.
//!
//! A schema whose home is Rust ([`RUST_TYPE`]) is that Rust type. Code that names one cannot live
//! in `rsfx`, which that type's crate depends on, so a crate that imports it holds it: see [`plan`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rsfx::codegen::{self, capitalize, words};
use rsfx::schema::representation::{RUST_PARAMETERS, RUST_TYPE};
use rsfx::schema::{MultiDocument, Representation};
use serde_json::Value;

use crate::resolve::ImportTarget;
use crate::world::{
    EndpointItem, Export, GroupItem, ItemKind, MemberItem, PayloadItem, RpcItem, SuccessEncoding,
    Unsupported, WorkflowItem, World,
};
use crate::{Config, Crate, Import};

/// The generated Rust for one TypeScript file.
#[derive(Debug)]
pub struct RustFile {
    /// The TypeScript file as `<package name>/<path in package>`.
    pub key: String,
    pub source: PathBuf,
    /// Where the file lives in the cache.
    pub path: PathBuf,
    /// Module path in the `rsfx` crate, under `__files`.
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
    /// The module that defines `item`, as an importing crate names it, when that is not this
    /// file's module in `rsfx`: a Rust type's own, or the generated code a crate holds.
    pub at: Option<String>,
    /// For an RPC group at `at`: the module of its RPCs there.
    pub module: Option<String>,
    /// The crate at `at`, which an importing crate must name.
    pub host: Option<Home>,
    /// It names Rust types and no crate imports it, so nothing holds its Rust code yet.
    pub unplanned: bool,
    /// No crate could hold its Rust code. That depends on what imports it, so importing it asks the
    /// build script to plan again.
    pub replan: bool,
}

/// The crate that defines an export's Rust item, other than `rsfx`.
#[derive(Debug)]
pub struct Home {
    pub krate: String,
    /// The package `krate` belongs to, which is what a dependency on it is keyed by.
    pub package: String,
    /// The importers the plan made it for. A Rust type's own crate has none.
    pub planned: Vec<String>,
    /// The root file that brings the generated code it holds. A Rust type's own crate has none.
    pub root: Option<PathBuf>,
    /// Whether that root file had an `import!` when the plan was made.
    pub root_import: bool,
}

/// The generated code a crate holds because it names Rust types that `rsfx` cannot name. The
/// crate's first `import!` in its root file brings it, through `rsfx::__host!`, as a module
/// `__rsfx`.
#[derive(Debug)]
pub struct Hosted {
    /// The crate, in [`Config::crates`].
    pub krate: usize,
    pub files: Vec<HostedFile>,
}

/// One TypeScript file's code in a [`Hosted`].
#[derive(Debug)]
pub struct HostedFile {
    /// Module path under `__rsfx`, as under `__files` in `rsfx`.
    pub module: Vec<String>,
    pub path: PathBuf,
    pub content: String,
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
    pub hosted: Vec<Hosted>,
    /// What the `rsfx` crate includes from `OUT_DIR`.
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
    let file_key = |file: usize| {
        let file = &world.files[file];
        format!("{}/{}", world.packages[file.package].name, file.file)
    };
    let reference_of = |item: usize| match &world.items[item].kind {
        ItemKind::Schema { representation, .. } => world.representations[*representation]["$ref"]
            .as_str()
            .map(str::to_string),
        ItemKind::Constant { .. }
        | ItemKind::RpcGroup { .. }
        | ItemKind::Middleware { .. }
        | ItemKind::HttpApi { .. } => None,
    };

    // A schema whose home is Rust is that type.
    let rust_home: Vec<Option<String>> = world
        .items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::Schema { representation, .. } => {
                codegen::rust_type(&representations[*representation], &document.references)
                    .map(str::to_string)
            }
            _ => None,
        })
        .collect();
    let names_rust: Vec<bool> = world
        .items
        .iter()
        .zip(&rust_home)
        .map(|(item, rust)| {
            rust.is_none()
                && item_representations(world, &item.kind).any(|representation| {
                    names_rust_type(&world.representations[representation], &world.references)
                })
        })
        .collect();

    // Which items cross: each one generated alone, with everything it reaches. A group always
    // crosses, and each of its RPCs crosses or not on its own: the RPC's parts, then the failures
    // this group's middleware adds.
    let mut failed: HashMap<usize, String> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        let result = match &item.kind {
            ItemKind::Schema { .. } if rust_home[index].is_some() => Ok(()),
            ItemKind::Schema { representation, .. } => {
                document.representations = vec![representations[*representation].clone()];
                codegen::generate(&document, std::slice::from_ref(&item.name))
                    .map(drop)
                    .map_err(|errors| join_errors(&errors))
            }
            ItemKind::RpcGroup { .. }
            | ItemKind::Middleware { error: None, .. }
            | ItemKind::HttpApi { .. } => Ok(()),
            ItemKind::Middleware {
                error: Some(error), ..
            } => {
                document.representations = vec![representations[*error].clone()];
                codegen::generate(&document, &[format!("{}Error", item.name)])
                    .map(drop)
                    .map_err(|errors| format!("its error {}", join_errors(&errors)))
            }
            ItemKind::Constant { value } => constant(&item.name, value).map(drop),
        };
        if let Err(reason) = result {
            failed.insert(index, reason);
        }
    }
    // An item whose Rust name is the problem has no placeholder: it would take that name too.
    let named: Vec<usize> = (0..world.items.len())
        .filter(|&index| rust_home[index].is_none())
        .collect();
    let exports: Vec<(usize, &str, &ItemKind)> = named
        .iter()
        .map(|&index| {
            let item = &world.items[index];
            (item.home, item.name.as_str(), &item.kind)
        })
        .collect();
    let mut nameless: HashSet<usize> = HashSet::new();
    for (&index, problem) in named.iter().zip(export_name_problems(&exports)) {
        if let Some(problem) = problem {
            nameless.insert(index);
            failed.insert(index, problem);
        }
    }
    let mut own_problems: Vec<Option<String>> = world
        .rpcs
        .iter()
        .map(|rpc| match &rpc.problem {
            Some(problem) => Some(with_filter_fix(problem)),
            None => {
                let parts = [
                    ("payload", rpc.payload),
                    ("success", rpc.success),
                    ("error", rpc.error),
                ];
                parts_problem(
                    &format!("RPC `{}`", rpc.tag),
                    &parts,
                    &representations,
                    &mut document,
                )
            }
        })
        .collect();
    let mut failure_problems: HashMap<(usize, usize), String> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        let ItemKind::RpcGroup { members } = &item.kind else {
            continue;
        };
        for (at, member) in members.iter().enumerate() {
            let tag = &world.rpcs[member.rpc].tag;
            if let Some(problem) = parts_problem(
                &format!("RPC `{tag}`"),
                &[("failure", member.failure)],
                &representations,
                &mut document,
            ) {
                failure_problems.insert((index, at), problem);
            }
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
                ItemKind::Schema { representation, .. } => cause(representation),
                _ => None,
            };
            (
                index,
                cause.map_or_else(|| reason.clone(), |cause| format!("it {cause}")),
            )
        })
        .collect();
    let caused_by = |tag: &str, parts: &[(&str, Option<usize>)]| {
        parts.iter().find_map(|(part, representation)| {
            representation
                .and_then(cause)
                .map(|cause| format!("the {part} of RPC `{tag}` {cause}"))
        })
    };
    for (rpc, problem) in world.rpcs.iter().zip(&mut own_problems) {
        if rpc.problem.is_none() && problem.is_some() {
            let parts = [
                ("payload", rpc.payload),
                ("success", rpc.success),
                ("error", rpc.error),
            ];
            if let Some(cause) = caused_by(&rpc.tag, &parts) {
                *problem = Some(cause);
            }
        }
    }
    for (&(index, at), problem) in &mut failure_problems {
        let ItemKind::RpcGroup { members } = &world.items[index].kind else {
            continue;
        };
        let member = &members[at];
        if let Some(cause) = caused_by(&world.rpcs[member.rpc].tag, &[("failure", member.failure)])
        {
            *problem = cause;
        }
    }
    // Why each RPC of each group cannot be used there, if it cannot.
    let mut rpc_problems: HashMap<usize, Vec<Option<String>>> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        let ItemKind::RpcGroup { members } = &item.kind else {
            continue;
        };
        let tags: Vec<&str> = members
            .iter()
            .map(|member| world.rpcs[member.rpc].tag.as_str())
            .collect();
        let problems = name_problems(&tags)
            .into_iter()
            .zip(members.iter().enumerate())
            .map(|(problem, (at, member))| {
                problem
                    .or_else(|| own_problems[member.rpc].clone())
                    .or_else(|| member.problem.as_deref().map(with_filter_fix))
                    .or_else(|| failure_problems.get(&(index, at)).cloned())
            })
            .collect();
        rpc_problems.insert(index, problems);
    }
    // Why each endpoint of each HTTP API cannot be used, if it cannot, by group.
    let mut endpoint_problems: HashMap<usize, Vec<Vec<Option<String>>>> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        let ItemKind::HttpApi { groups, .. } = &item.kind else {
            continue;
        };
        let names = endpoint_name_problems(groups);
        let problems = groups
            .iter()
            .zip(names)
            .map(|(group, names)| {
                group
                    .endpoints
                    .iter()
                    .zip(names)
                    .map(|(endpoint, name)| {
                        let owner = format!("endpoint `{}`", endpoint.name);
                        let parts = endpoint_parts(endpoint);
                        let caused = |problem: String| {
                            parts
                                .iter()
                                .find_map(|(part, representation)| {
                                    let cause = representation.and_then(cause)?;
                                    Some(format!("the {part} of {owner} {cause}"))
                                })
                                .unwrap_or(problem)
                        };
                        name.or_else(|| endpoint.problem.as_deref().map(with_filter_fix))
                            .or_else(|| {
                                parts_problem(&owner, &parts, &representations, &mut document)
                                    .map(caused)
                            })
                    })
                    .collect()
            })
            .collect();
        endpoint_problems.insert(index, problems);
    }
    let mut failed = caused;
    // Each RPC is defined once, in the module of a group that can use it: the smallest, which is
    // the one the others merge. The other groups re-export it. A group that names no Rust type
    // comes first: `rsfx` can hold it, and a crate can name `rsfx` but not the other way round.
    let rank = |group: usize| match &world.items[group].kind {
        ItemKind::RpcGroup { members } => (names_rust[group], members.len()),
        _ => (true, usize::MAX),
    };
    let mut rpc_homes: Vec<Option<usize>> = vec![None; world.rpcs.len()];
    for (index, item) in world.items.iter().enumerate() {
        let ItemKind::RpcGroup { members } = &item.kind else {
            continue;
        };
        if failed.contains_key(&index) {
            continue;
        }
        for (member, problem) in members.iter().zip(&rpc_problems[&index]) {
            let home = &mut rpc_homes[member.rpc];
            if problem.is_none() && home.is_none_or(|home| rank(index) < rank(home)) {
                *home = Some(index);
            }
        }
    }

    // Where each item's code lives: `None` is `rsfx`, `Some` a crate that imports it.
    let crates: &[Crate] = config.crates.as_deref().unwrap_or_default();
    let candidates: Vec<bool> = (0..world.items.len())
        .map(|index| !failed.contains_key(&index) && rust_home[index].is_none())
        .collect();
    let plan = plan(
        world,
        config,
        &candidates,
        &rpc_homes,
        &rpc_problems,
        &endpoint_problems,
    );
    let mut unplanned = HashSet::new();
    let mut misplaced = HashSet::new();
    let mut location: Vec<Option<usize>> = vec![None; world.items.len()];
    for (index, placed) in plan.items.iter().enumerate() {
        match placed {
            Placed::At(host) => location[index] = *host,
            Placed::Unplanned => {
                unplanned.insert(index);
            }
            Placed::Failed { reason, .. } => {
                failed.insert(index, reason.clone());
                misplaced.insert(index);
            }
        }
    }
    let importers = |index: usize| -> Vec<String> {
        plan.importers[index]
            .iter()
            .map(|&krate| crates[krate].name.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };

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
    // Where each reference's type lives, as `location` for items.
    let mut reference_location: HashMap<String, Option<usize>> = HashMap::new();
    let generated = |index: usize| {
        !failed.contains_key(&index) && rust_home[index].is_none() && !unplanned.contains(&index)
    };
    for (index, item) in world.items.iter().enumerate() {
        if !generated(index) {
            continue;
        }
        let name = rust_item_name(&item.name, &item.kind);
        used[item.home].insert(name.clone());
        if let Some(reference) = reference_of(index)
            && !homes.contains_key(&reference)
        {
            homes.insert(reference.clone(), (item.home, name));
            reference_location.insert(reference, location[index]);
        }
    }
    let mut extra: Vec<Vec<String>> = vec![Vec::new(); world.files.len()];
    for (index, item) in world.items.iter().enumerate() {
        if !generated(index) {
            continue;
        }
        // An endpoint with a problem generates nothing, so what only it reaches stays out.
        let representations: Vec<usize> = match &item.kind {
            ItemKind::HttpApi { groups, .. } => groups
                .iter()
                .zip(&endpoint_problems[&index])
                .flat_map(|(group, problems)| group.endpoints.iter().zip(problems))
                .filter(|(_, problem)| problem.is_none())
                .flat_map(|(endpoint, _)| {
                    endpoint_parts(endpoint)
                        .into_iter()
                        .filter_map(|(_, at)| at)
                })
                .collect(),
            kind => item_representations(world, kind).collect(),
        };
        let reached = representations.into_iter().flat_map(|representation| {
            reachable(&world.representations[representation], &world.references)
        });
        for reference in reached.collect::<Vec<_>>() {
            if homes.contains_key(&reference) {
                continue;
            }
            // Effect's own schemas, such as `effect/HttpApiError/Conflict`, take their last segment.
            let base = match reference.rsplit_once('/') {
                Some((_, last)) => last.strip_suffix("Encoded").unwrap_or(last).to_string(),
                None => reference.clone(),
            };
            let mut name = base.clone();
            let mut suffix = 1;
            while used[item.home].contains(&codegen::pascal_case(&name)) {
                suffix += 1;
                name = format!("{base}{suffix}");
            }
            used[item.home].insert(codegen::pascal_case(&name));
            extra[item.home].push(reference.clone());
            let at = match plan.extras.get(&reference) {
                Some(Placed::At(host)) => *host,
                _ => None,
            };
            reference_location.insert(reference.clone(), at);
            homes.insert(reference, (item.home, codegen::pascal_case(&name)));
        }
    }

    // A file's module for the code that lives `at`, as code that lives `from` names it. Only a
    // binary or a test itself names the code it holds, as nothing depends on it.
    let module_in = |file: usize, at: &Option<usize>, from: &Option<usize>| {
        let root = match (at, from) {
            (None, None) => "crate::__files".to_string(),
            (None, Some(_)) => "::rsfx::__files".to_string(),
            (Some(krate), _) if at == from || !crates[*krate].lib => "crate::__rsfx".to_string(),
            (Some(krate), _) => format!("::{}::__rsfx", crates[*krate].name),
        };
        format!("{root}::{}", modules[file].join("::"))
    };
    // Every reference's Rust type as code that lives `from` names it: an RPC group's module names
    // them all.
    let paths_from = |from: &Option<usize>| -> HashMap<String, String> {
        let mut paths: HashMap<String, String> = homes
            .iter()
            .map(|(reference, (home, name))| {
                let at = &reference_location[reference.as_str()];
                (
                    reference.clone(),
                    format!("{}::{name}", module_in(*home, at, from)),
                )
            })
            .collect();
        // A library names its own Rust types from `crate`: in its unit tests `::{name}` is
        // another crate, when it lists itself as a dev-dependency.
        if let Some(krate) = from.filter(|krate| crates[*krate].lib) {
            let prefix = format!("{}::", crates[krate].name);
            for (reference, node) in &world.references {
                let rest = node
                    .as_object()
                    .and_then(|node| rust_type_of(node, &world.references))
                    .and_then(|path| path.strip_prefix(&prefix));
                if let Some(rest) = rest {
                    paths.insert(reference.clone(), format!("crate::{rest}"));
                }
            }
        }
        paths
    };
    // Whether code that lives `from` can name code that lives `at`.
    let names = |from: &Option<usize>, at: &Option<usize>| match (from, at) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(from), Some(at)) => from == at || crates[*from].names.contains(&crates[*at].name),
    };
    let tags_of = |members: &[MemberItem]| -> Vec<String> {
        members
            .iter()
            .map(|member| world.rpcs[member.rpc].tag.clone())
            .collect()
    };

    // Each group's own definitions first, since a group re-exports what another one defines.
    let mut definitions: HashMap<usize, Result<Definitions, String>> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        if let ItemKind::RpcGroup { members } = &item.kind
            && !failed.contains_key(&index)
        {
            let group = Group {
                index,
                module: &module_name(&item.name),
                members,
                problems: &rpc_problems[&index],
            };
            let defined = define_group(
                &group,
                &world.rpcs,
                &rpc_homes,
                &representations,
                &mut document,
                &paths_from(&location[index]),
            );
            definitions.insert(index, defined);
        }
    }
    let group_path = |index: usize, from: &Option<usize>| {
        let item = &world.items[index];
        format!(
            "{}::{}",
            module_in(item.home, &location[index], from),
            rust_item_name(&item.name, &item.kind)
        )
    };
    let group_rpcs = |index: usize| -> HashSet<usize> {
        match &world.items[index].kind {
            ItemKind::RpcGroup { members } => members.iter().map(|member| member.rpc).collect(),
            _ => HashSet::new(),
        }
    };

    let mut files = Vec::new();
    let mut hosted_files: BTreeMap<usize, Vec<HostedFile>> = BTreeMap::new();
    for (index, file) in world.files.iter().enumerate() {
        let package = &world.packages[file.package];
        let key = format!("{}/{}", package.name, file.file);
        let source = file
            .file
            .split('/')
            .fold(package.dir.clone(), |path, segment| path.join(segment));
        // The file's code in each place it lives: `rsfx`, and each crate that holds some.
        let mut sections: BTreeMap<Option<usize>, String> = BTreeMap::from([(None, String::new())]);
        for (item_index, item) in world.items.iter().enumerate() {
            if item.home == index && generated(item_index) {
                sections.entry(location[item_index]).or_default();
            }
        }
        for reference in &extra[index] {
            sections.entry(reference_location[reference]).or_default();
        }
        for (at, content) in &mut sections {
            // (Rust name, representation as JSON, representation) of each type defined here.
            let mut entries: Vec<(String, Value, Representation)> = Vec::new();
            for (item_index, item) in world.items.iter().enumerate() {
                if item.home != index || !generated(item_index) || location[item_index] != *at {
                    continue;
                }
                if let ItemKind::Schema { representation, .. } = &item.kind {
                    entries.push((
                        item.name.clone(),
                        world.representations[*representation].clone(),
                        representations[*representation].clone(),
                    ));
                }
            }
            for reference in &extra[index] {
                if reference_location[reference] != *at {
                    continue;
                }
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
            let external: HashMap<String, String> = paths_from(at)
                .into_iter()
                .filter(|(reference, _)| {
                    homes.get(reference).is_none_or(|(home, _)| {
                        *home != index || reference_location[reference.as_str()] != *at
                    })
                })
                .collect();
            document.representations = roots;
            let schemas =
                codegen::generate_module(&document, &names, &external).map_err(|errors| {
                    let reasons: Vec<String> = errors.iter().map(ToString::to_string).collect();
                    format!("cannot generate Rust for {key}: {}", reasons.join("; "))
                })?;
            let source = source.display();
            *content = match at {
                None => {
                    format!("// Generated by rsfx from {source} ({key}). Edits are overwritten.\n")
                }
                Some(krate) => format!(
                    "// Generated by rsfx from {source} ({key}) for the Rust crate `{}`, which imports it and names the Rust types it names. Edits are overwritten.\n",
                    crates[*krate].name
                ),
            };
            // Our header replaces the generator's own.
            content.push_str(schemas.strip_prefix("//").map_or(schemas.as_str(), |rest| {
                rest.split_once('\n').map_or("", |(_, rest)| rest)
            }));
        }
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
                let content = sections.entry(None).or_default();
                let item = Some(unusable_name(export)).filter(|item| {
                    is_ident(item)
                        && !matches!(export, Export::Item { item, .. } if nameless.contains(item))
                });
                if let Some(item) = &item {
                    content.push_str(&format!("\n{}", placeholder(item, &from, &reason)));
                }
                // A group that cannot cross still has its module, so naming an RPC in it fails
                // where it is named, with the group's reason.
                if let Export::Item { item: index, .. } = export
                    && let ItemKind::RpcGroup { members } = &world.items[*index].kind
                    && !nameless.contains(index)
                {
                    groups.push(name.to_string());
                    let tags = tags_of(members);
                    content.push_str(&unusable_group_module(name, &tags, &from, &reason));
                }
                exports.push(Exported {
                    name: name.to_string(),
                    item,
                    unusable: Some(reason),
                    unusable_rpcs: Vec::new(),
                    at: None,
                    module: None,
                    host: None,
                    unplanned: false,
                    replan: matches!(export, Export::Item { item, .. } if misplaced.contains(item)),
                });
                continue;
            }
            let Export::Item { name, item } = export else {
                unreachable!("an unsupported export has a reason");
            };
            let entry = &world.items[*item];
            if let Some(path) = &rust_home[*item] {
                let (module, ty) = path.rsplit_once("::").unwrap_or(("", path));
                let krate = module.split("::").next().unwrap_or(module);
                exports.push(Exported {
                    name: name.clone(),
                    item: Some(ty.to_string()),
                    unusable: None,
                    unusable_rpcs: Vec::new(),
                    at: Some(format!("::{module}")),
                    module: None,
                    host: Some(Home {
                        krate: krate.to_string(),
                        package: crates
                            .iter()
                            .find(|own| own.lib && own.name == krate)
                            .map_or_else(
                                || crate::resolve::package_of(krate).to_string(),
                                |own| own.package.clone(),
                            ),
                        planned: Vec::new(),
                        root: None,
                        root_import: true,
                    }),
                    unplanned: false,
                    replan: false,
                });
                continue;
            }
            if unplanned.contains(item) {
                exports.push(Exported {
                    name: name.clone(),
                    item: None,
                    unusable: None,
                    unusable_rpcs: Vec::new(),
                    at: None,
                    module: None,
                    host: None,
                    unplanned: true,
                    replan: false,
                });
                continue;
            }
            let at = &location[*item];
            let own = rust_item_name(&entry.name, &entry.kind);
            let local = rust_item_name(name, &entry.kind);
            let mut unusable_rpcs = Vec::new();
            if let ItemKind::RpcGroup { members } = &entry.kind {
                groups.push(name.clone());
                for (tag, problem) in tags_of(members).into_iter().zip(&rpc_problems[item]) {
                    if let Some(problem) = problem {
                        unusable_rpcs.push((tag, problem.clone()));
                    }
                }
            }
            if let ItemKind::HttpApi { .. } = &entry.kind {
                groups.push(name.clone());
            }
            // An importing crate names code a crate holds where it is defined.
            let (at_path, at_module, named, host) = match at {
                None => (None, None, local.clone(), None),
                Some(krate) => (
                    Some(module_in(entry.home, at, &None)),
                    Some(module_name(&entry.name)),
                    own.clone(),
                    Some(Home {
                        krate: crates[*krate].name.clone(),
                        package: crates[*krate].package.clone(),
                        planned: importers(*item),
                        root: Some(crates[*krate].root_file()),
                        root_import: crates[*krate].root_import,
                    }),
                ),
            };
            let content = sections.entry(*at).or_default();
            if entry.home == index && entry.name == *name {
                defines.push(name.clone());
                let code = match &entry.kind {
                    ItemKind::Constant { value } => constant(name, value),
                    ItemKind::RpcGroup { members } => {
                        let group = Group {
                            index: *item,
                            module: &module_name(name),
                            members,
                            problems: &rpc_problems[item],
                        };
                        let shared = |rpc: usize| {
                            let home = rpc_homes[rpc]?;
                            let names = match definitions.get(&home)? {
                                Ok(defined) => defined.names.get(&rpc)?.clone(),
                                Err(_) => return None,
                            };
                            let module = module_name(&world.items[home].name);
                            let file = module_in(world.items[home].home, &location[home], at);
                            Some((format!("{file}::{module}"), names))
                        };
                        // `Includes` for every other group whose RPCs this one holds, each
                        // usable, and whose code it can name.
                        let holds: HashSet<usize> = members
                            .iter()
                            .zip(&rpc_problems[item])
                            .filter(|(_, problem)| problem.is_none())
                            .map(|(member, _)| member.rpc)
                            .collect();
                        let mut includes: Vec<String> = definitions
                            .iter()
                            .filter(|(other, defined)| {
                                **other != *item
                                    && generated(**other)
                                    && defined.is_ok()
                                    && names(at, &location[**other])
                                    && group_rpcs(**other).is_subset(&holds)
                            })
                            .map(|(other, _)| {
                                let other_item = &world.items[*other];
                                // A group of the same file is in scope; a path to it trips
                                // `unused_qualifications` in a crate that holds this code.
                                match other_item.home == index && location[*other] == *at {
                                    true => rust_item_name(&other_item.name, &other_item.kind),
                                    false => group_path(*other, at),
                                }
                            })
                            .collect();
                        includes.sort();
                        definitions[item].clone().map(|defined| {
                            group_source(
                                &local,
                                &group,
                                &defined,
                                &world.rpcs,
                                &key,
                                &shared,
                                &includes,
                            )
                        })
                    }
                    ItemKind::Middleware { key, error } => middleware(
                        name,
                        key,
                        *error,
                        &representations,
                        &mut document,
                        &paths_from(at),
                    ),
                    ItemKind::HttpApi { identifier, groups } => http_api(
                        name,
                        identifier,
                        groups,
                        &endpoint_problems[item],
                        &representations,
                        &mut document,
                        &paths_from(at),
                        &key,
                    ),
                    ItemKind::Schema { workflow: None, .. } => Ok(String::new()),
                    ItemKind::Schema {
                        workflow: Some(workflow),
                        ..
                    } => workflow_impl(
                        name,
                        workflow,
                        &representations,
                        &mut document,
                        &paths_from(at),
                    ),
                };
                if let (Ok(_), ItemKind::Schema { .. }, None) = (&code, &entry.kind, at) {
                    schemas.push((name.clone(), local.clone()));
                }
                match code {
                    Ok(code) if code.is_empty() => {}
                    Ok(code) => content.push_str(&format!("\n{code}")),
                    // Never expected: each part already generated alone.
                    Err(reason) => {
                        content.push_str(&format!("\n{}", placeholder(&local, &key, &reason)));
                        if let ItemKind::RpcGroup { members } = &entry.kind {
                            let tags = tags_of(members);
                            content.push_str(&unusable_group_module(name, &tags, &key, &reason));
                        }
                        exports.push(Exported {
                            name: name.clone(),
                            item: Some(local),
                            unusable: Some(reason),
                            unusable_rpcs: Vec::new(),
                            at: at_path,
                            module: at_module,
                            host,
                            unplanned: false,
                            replan: false,
                        });
                        continue;
                    }
                }
            } else if at.is_none() {
                let home = module_in(entry.home, at, at);
                let alias = |own: &str, local: &str| match own == local {
                    true => String::new(),
                    false => format!(" as {local}"),
                };
                let _ = writeln!(content, "\npub use {home}::{own}{};", alias(&own, &local));
                if let ItemKind::RpcGroup { .. } | ItemKind::HttpApi { .. } = entry.kind {
                    let (own, local) = (module_name(&entry.name), module_name(name));
                    let _ = writeln!(content, "pub use {home}::{own}{};", alias(&own, &local));
                }
            }
            exports.push(Exported {
                name: name.clone(),
                item: Some(named),
                unusable: None,
                unusable_rpcs,
                at: at_path,
                module: at_module,
                host,
                unplanned: false,
                replan: false,
            });
        }
        let content = sections.remove(&None).unwrap_or_default();
        let cached = |root: &Path| {
            format!("{}/{}", package.name, rust_file_name(&file.file))
                .split('/')
                .fold(root.to_path_buf(), |path, segment| path.join(segment))
        };
        for (at, content) in sections {
            // A file that only re-exports what a crate holds has nothing of its own there.
            let (Some(krate), false) = (at, content.is_empty()) else {
                continue;
            };
            // `_` starts no npm package name, so no package folder takes this one.
            let folder = crates[krate].root.trim_end_matches(".rs").split('/').fold(
                cache.join("_crates").join(&crates[krate].package),
                |path, segment| path.join(segment),
            );
            hosted_files.entry(krate).or_default().push(HostedFile {
                module: modules[index].clone(),
                path: cached(&folder),
                content,
            });
        }
        files.push(RustFile {
            key,
            source,
            path: cached(cache),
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
    let hosted: Vec<Hosted> = hosted_files
        .into_iter()
        .map(|(krate, files)| Hosted { krate, files })
        .collect();
    let lib = lib_source(world, config, &files, &specifiers, &hosted)?;
    Ok(Generated {
        files,
        specifiers,
        hosted,
        lib,
    })
}

/// The `rsfx` crate's imports when nothing could be generated: every import reports `message`.
pub fn failed_lib(message: &str) -> String {
    format!(
        "#[doc(hidden)]\n#[macro_export]\nmacro_rules! __import {{\n    ($($input:tt)*) => {{ ::core::compile_error!({message:?}); }};\n}}\n#[doc(hidden)]\n#[macro_export]\nmacro_rules! __host {{\n    ($($input:tt)*) => {{}};\n}}\n"
    )
}

fn lib_source(
    world: &World,
    config: &Config,
    files: &[RustFile],
    specifiers: &[Specifier],
    hosted: &[Hosted],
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
    // Hidden modules, so a package named `http` cannot clash with `rsfx::http`.
    let mut out = String::from("#[doc(hidden)]\npub mod __files {\n");
    hidden.print(&mut out, 1);
    out.push_str("}\n#[doc(hidden)]\npub mod __packages {\n");
    public.print(&mut out, 1);
    out.push_str("}\n");
    roundtrip_table(&mut out, config, files);

    out.push_str("\n#[doc(hidden)]\n#[macro_export]\nmacro_rules! __import {\n");
    let arm = |out: &mut String, head: String, body: String| {
        let _ = writeln!(
            out,
            "    ({head} $alias:ident $module:ident $request:literal) => {{ {body} }};"
        );
    };
    let error = |message: &str| format!("::core::compile_error!({message:?});");
    let requests = config.macro_path(&crate::requests_file(&config.cache));
    let crates: &[Crate] = config.crates.as_deref().unwrap_or_default();
    // An RPC group brings the module of its RPCs along, named after the alias (`$module`). A
    // name that cannot be used in Rust imports its placeholder, which fails where it is used.
    let uses_of = |file: &RustFile, path: &str, export: &Exported| match &export.item {
        _ if export.unplanned => format!(
            "$crate::__import_request!({requests:?} $request {name:?} {name:?});",
            name = export.name
        ),
        Some(item) => {
            let path = export.at.as_deref().unwrap_or(path);
            let mut uses = format!("use {path}::{item} as $alias;");
            if file.groups.contains(&export.name) {
                let module = export
                    .module
                    .clone()
                    .unwrap_or_else(|| module_name(&export.name));
                let _ = write!(uses, " use {path}::{module} as $module;");
            }
            // Code in another crate: only a crate that depends on it, by its own name, can name it.
            match &export.host {
                // A crate whose root file has no `import!` cannot bring the code it holds: only
                // an `import!` added there since, which replans, would.
                Some(Home {
                    krate,
                    root: Some(root),
                    root_import: false,
                    ..
                }) => error(&format!(
                    "`{krate}` holds the Rust code of `{}`, which names Rust types, and its root file {} brings it with its first `import!`. Fix: move one of `{krate}`'s `import!`s to the top of {}",
                    export.name,
                    root.display(),
                    root.display()
                )),
                Some(home) => {
                    let renamers: Vec<&str> = crates
                        .iter()
                        .filter(|krate| krate.renamed.contains_key(&home.krate))
                        .map(|krate| krate.name.as_str())
                        .collect();
                    let root = home
                        .root
                        .as_ref()
                        .map(|root| config.macro_path(root))
                        .unwrap_or_default();
                    format!(
                        "$crate::__home_dependency!({} {:?} $alias [{}] [{}] {root:?} {requests:?} $request {{ {uses} }});",
                        home.krate,
                        home.package,
                        home.planned.join(" "),
                        renamers.join(" ")
                    )
                }
                None => uses,
            }
        }
        None => {
            let reason = export.unusable.as_deref().unwrap_or_default();
            error(&format!(
                "`{}` cannot be used in Rust: {reason}",
                export.name
            ))
        }
    };
    let uses = |file: &RustFile, path: &str, export: &Exported| {
        let uses = uses_of(file, path, export);
        match export.replan {
            true => format!("$crate::__replan!({requests:?} $request); {uses}"),
            false => uses,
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
        let mut path = vec!["$crate::__packages".to_string()];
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
        "    ($kind:ident $package:literal $path:literal $name:ident $alias:ident $module:ident $request:literal) => {{ $crate::__import_request!({requests:?} $request $package); }};",
    );
    out.push_str("}\n");
    host_macro(&mut out, config, hosted)?;
    Ok(out)
}

/// `__host!("package" crate "file")`, which the first `import!` of each file expands: in each
/// [`Hosted`] crate's root file, the code it holds. Elsewhere, a check that the root files that
/// bring code it may name still have their `import!`. A package and a root file name one crate,
/// where two crates of the workspace can share a name. A library and a binary of one package can
/// share one too, so their other files check both roots.
fn host_macro(out: &mut String, config: &Config, hosted: &[Hosted]) -> Result<(), String> {
    let crates: &[Crate] = config.crates.as_deref().unwrap_or_default();
    let requests = config.macro_path(&crate::requests_file(&config.cache));
    let request = |krate: &Crate| format!("{}\t#host\t{}", krate.dir.display(), krate.name);
    // Whether the root file still has an `import!`, as the plan assumes: if not, the plan is stale.
    let root_import = |krate: &Crate| {
        format!(
            "$crate::__root_import!({:?} {requests:?} {:?} {:?});",
            config.macro_path(&krate.root_file()),
            request(krate),
            krate.name
        )
    };
    out.push_str("\n#[doc(hidden)]\n#[macro_export]\nmacro_rules! __host {\n");
    // A crate's other files, by package and crate name, after every root file's arm.
    let mut elsewhere: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for host in hosted {
        let krate = &crates[host.krate];
        let (name, root, package) = (&krate.name, &krate.root, &krate.package);
        let elsewhere = elsewhere.entry((package, name)).or_default();
        if !krate.root_import {
            // The root file gained an `import!` since the build script last ran. Until it runs
            // again, each import of the code this crate holds fails (see `uses_of`).
            let _ = writeln!(
                out,
                "    ({package:?} {name} {root:?}) => {{ $crate::__import_request!({requests:?} {:?} {name:?}); }};",
                request(krate)
            );
            continue;
        }
        let mut tree = Tree::default();
        for file in &host.files {
            let path = config.macro_path(&file.path);
            tree.insert(&file.module, Leaf::File(path.into()))?;
        }
        let mut body = String::from("            $crate::__host_files! {\n");
        tree.print(&mut body, 4);
        body.push_str("            }\n");
        // The libraries it depends on whose code its own may name must still bring theirs.
        let held_below: String = hosted
            .iter()
            .filter(|other| other.krate != host.krate)
            .map(|other| &crates[other.krate])
            .filter(|other| other.lib && other.root_import && krate.names.contains(&other.name))
            .map(|other| format!("        {}\n", root_import(other)))
            .collect();
        // A crate its code names that it depends on only under a target or a feature.
        let conditional: String = krate
            .conditional
            .iter()
            .filter(|(dependency, _)| {
                let path = format!("::{dependency}::");
                host.files.iter().any(|file| file.content.contains(&path))
            })
            .map(|(dependency, condition)| {
                let message = format!(
                    "`{name}` holds Rust code that names `{dependency}`, which {} has only under `cfg({condition})`. Fix: depend on `{dependency}` on every target and feature, or import from a crate that does",
                    krate.dir.join("Cargo.toml").display()
                );
                format!("        #[cfg(not({condition}))]\n        ::core::compile_error!({message:?});\n")
            })
            .collect();
        let message = format!(
            "the first `import!` in {root} brings the Rust code `{name}` holds for its imports, so it must be outside any `mod`. Fix: move it to the top of {root}"
        );
        let gated = format!(
            "the first `import!` in {root} brings the Rust code `{name}` holds for its imports, so it cannot be under a `#[cfg]`. Fix: put an `import!` without one above it"
        );
        let _ = writeln!(
            out,
            "    ({package:?} {name} {root:?} gated) => {{ ::core::compile_error!({gated:?}); }};"
        );
        let _ = writeln!(
            out,
            "    ({package:?} {name} {root:?}) => {{\n{held_below}{conditional}        #[doc(hidden)]\n        #[allow(missing_docs, unreachable_pub, unused, clippy::all)]\n        pub mod __rsfx {{\n{body}        }}\n        const _: () = ::core::assert!(::rsfx::__is_root(::core::module_path!()), {message:?});\n    }};"
        );
        // The root file may have lost its `import!` since the build script last ran.
        elsewhere.push(root_import(krate));
    }
    for ((package, name), checks) in elsewhere {
        let _ = writeln!(
            out,
            "    ({package:?} {name} $file:literal $($gated:ident)?) => {{ {} }};",
            checks.join(" ")
        );
    }
    out.push_str("    ($($input:tt)*) => {};\n}\n");
    Ok(())
}

/// What `rsfx::testing::roundtrip` sends through Effect: every schema Rust can use, and the
/// `rsfx-codegen` to send it with. Compiled only with the `rsfx` crate's `roundtrip` feature.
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
                "    crate::roundtrip::Entry {{ file: {source:?}, name: {name:?}, echo: crate::roundtrip::echo::<{path}>, undefined_keys: crate::roundtrip::undefined_keys::<{path}> }},"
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
        // A file whose items all live in Rust crates generates nothing to glob.
        if let Some(Leaf::Glob(path)) = &self.leaf {
            let _ = writeln!(
                out,
                "{indent}#[allow(unused_imports)]\n{indent}pub use {path}::*;"
            );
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
        Unsupported::HttpApi => "it is an HttpApiGroup, and Rust generates the HttpApi that holds it. Fix: export the HttpApi and import that".into(),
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
    let subject = format!("`{name}` from `{from}` cannot be used in Rust");
    format!(
        "{}#[allow(non_camel_case_types)]\npub struct {name}(pub ()) where for<'a> &'a (): {name}CannotCross;\n",
        unmet(&format!("{name}CannotCross"), &subject, reason)
    )
}

/// A trait nothing implements, so its bound fails with `subject: reason` and the fix as a note.
fn unmet(name: &str, subject: &str, reason: &str) -> String {
    let (why, fix) = match reason.rsplit_once(". Fix: ") {
        Some((why, fix)) => (why, Some(fix)),
        None => (reason, None),
    };
    // `on_unimplemented` reads `{...}` as a parameter.
    let escape = |text: String| text.replace('{', "{{").replace('}', "}}");
    let message = escape(format!("{subject}: {why}"));
    let note = fix.map_or(String::new(), |fix| {
        format!(", note = {:?}", escape(format!("fix: {fix}")))
    });
    format!(
        "#[doc(hidden)]\n#[allow(non_camel_case_types)]\n#[diagnostic::on_unimplemented(message = {message:?}, label = \"used here\"{note})]\npub trait {name} {{}}\n"
    )
}

/// The module of a group that cannot cross: a placeholder for each RPC, failing with the group's
/// reason.
fn unusable_group_module(name: &str, tags: &[String], from: &str, reason: &str) -> String {
    let mut names: Vec<String> = tags.iter().filter_map(|tag| rpc_type(tag)).collect();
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
        ItemKind::Schema { .. }
        | ItemKind::RpcGroup { .. }
        | ItemKind::Middleware { .. }
        | ItemKind::HttpApi { .. } => codegen::pascal_case(name),
        ItemKind::Constant { .. } => words(name).join("_").to_ascii_uppercase(),
    }
}

/// The representations an item generates from.
fn item_representations<'a>(
    world: &'a World,
    kind: &'a ItemKind,
) -> impl Iterator<Item = usize> + 'a {
    let (schema, workflow, members, groups) = match kind {
        ItemKind::Schema {
            representation,
            workflow,
        } => (Some(*representation), workflow.as_ref(), &[][..], &[][..]),
        ItemKind::Middleware { error, .. } => (*error, None, &[][..], &[][..]),
        ItemKind::RpcGroup { members } => (None, None, members.as_slice(), &[][..]),
        ItemKind::HttpApi { groups, .. } => (None, None, &[][..], groups.as_slice()),
        ItemKind::Constant { .. } => (None, None, &[][..], &[][..]),
    };
    let parts = workflow.map_or([None, None], |workflow| [workflow.success, workflow.error]);
    let endpoints = groups
        .iter()
        .flat_map(|group| &group.endpoints)
        .flat_map(|endpoint| {
            endpoint_parts(endpoint)
                .into_iter()
                .filter_map(|(_, at)| at)
        });
    schema
        .into_iter()
        .chain(parts.into_iter().flatten())
        .chain(endpoints)
        .chain(members.iter().flat_map(|member| {
            let rpc = &world.rpcs[member.rpc];
            [rpc.payload, rpc.success, rpc.error, member.failure]
                .into_iter()
                .flatten()
        }))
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

/// For each export (its home file, name and kind), why it has no Rust name of its own: a name
/// Rust cannot use, or one another export of its file needs too.
fn export_name_problems(exports: &[(usize, &str, &ItemKind)]) -> Vec<Option<String>> {
    let mut needs: BTreeMap<(usize, String), Vec<usize>> = BTreeMap::new();
    let mut problems: Vec<Option<String>> = exports
        .iter()
        .enumerate()
        .map(|(index, &(home, name, kind))| {
            let rust = rust_item_name(name, kind);
            let usable = is_ident(&rust)
                && (matches!(kind, ItemKind::Constant { .. })
                    || !PRELUDE_TYPES.contains(&rust.as_str()));
            needs.entry((home, rust.clone())).or_default().push(index);
            (!usable).then(|| {
                format!(
                    "it would be `{rust}` in Rust, which Rust cannot use. Fix: rename the export"
                )
            })
        })
        .collect();
    for ((_, rust), users) in needs.into_iter().filter(|(_, users)| users.len() > 1) {
        let names: Vec<String> = users
            .iter()
            .map(|&user| format!("`{}`", exports[user].1))
            .collect();
        let problem = match names.as_slice() {
            [a, b] => format!(
                "the exports {a} and {b} both need the Rust name `{rust}`. Fix: rename one of them"
            ),
            _ => format!(
                "the exports {} all need the Rust name `{rust}`. Fix: rename all but one of them",
                names.join(", ")
            ),
        };
        for user in users {
            problems[user].get_or_insert_with(|| problem.clone());
        }
    }
    problems
}

/// For each RPC, why its tag gives it no Rust name of its own: no usable name, or a name another
/// RPC in the group needs too. Clashing RPCs share one placeholder, whose message names them all.
fn name_problems(tags: &[&str]) -> Vec<Option<String>> {
    let mut needs: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, tag) in tags.iter().enumerate() {
        if let Some(name) = rpc_type(tag) {
            for suffix in ["", "Success", "Error", "Failure"] {
                needs
                    .entry(format!("{name}{suffix}"))
                    .or_default()
                    .push(index);
            }
        }
    }
    let mut problems: Vec<Option<String>> = tags
        .iter()
        .map(|tag| match rpc_type(tag) {
            Some(_) => None,
            None => Some(format!(
                "the RPC `{tag}` would be the Rust type `{}`, which Rust cannot use. Fix: rename the tag",
                codegen::pascal_case(tag)
            )),
        })
        .collect();
    for (name, users) in needs.into_iter().filter(|(_, users)| users.len() > 1) {
        let tags: Vec<String> = users
            .iter()
            .map(|&user| format!("`{}`", tags[user]))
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

/// Why parts of an RPC cannot cross, if they cannot. They are generated alone, with everything
/// they reach.
fn parts_problem(
    owner: &str,
    parts: &[(&str, Option<usize>)],
    representations: &[Representation],
    document: &mut MultiDocument,
) -> Option<String> {
    let mut names = Vec::new();
    let mut labels = Vec::new();
    let mut roots = Vec::new();
    for (part, representation) in parts {
        if let Some(representation) = representation {
            names.push(format!("rpc_{part}"));
            labels.push(format!("the {part} of {owner}"));
            roots.push(representations[*representation].clone());
        }
    }
    if roots.is_empty() {
        return None;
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

/// One RPC group, with why each of its members cannot be used in it.
struct Group<'a> {
    index: usize,
    module: &'a str,
    members: &'a [MemberItem],
    problems: &'a [Option<String>],
}

/// What a group's module defines itself: the RPCs whose home it is, and its members' failures.
#[derive(Clone)]
struct Definitions {
    /// Its generated types and `impl Rpc`s.
    code: String,
    /// The items each RPC defined here brings, which groups that share it re-export.
    names: HashMap<usize, Vec<String>>,
    /// Every name the module defines.
    taken: HashSet<String>,
    /// Each member's `Failure` type as the group's `rpc_group!` names it, by member index.
    failures: HashMap<usize, String>,
}

/// Generates the RPCs whose home is `group`: each RPC's payload type, its inline success and
/// error types, and its `impl Rpc`. Then each member's failure where the group's middleware adds
/// to its error. Schemas the group names are already Rust types at `paths`.
fn define_group(
    group: &Group,
    rpcs: &[RpcItem],
    homes: &[Option<usize>],
    representations: &[Representation],
    document: &mut MultiDocument,
    paths: &HashMap<String, String>,
) -> Result<Definitions, String> {
    // A part is `None` when void or never, else the index of its root among `roots`, which the
    // generator turns into a type: a named schema's own type, an item for an inline struct or
    // union, a plain Rust type for anything else. A union of tagged errors becomes an enum that
    // decodes by `_tag`, with a `From` for each error.
    let mut names = Vec::new();
    let mut roots = Vec::new();
    let mut part = |representation: Option<usize>, inline: String| {
        representation.map(|representation| {
            names.push(inline);
            roots.push(representations[representation].clone());
            roots.len() - 1
        })
    };
    let mut defined = Vec::new();
    let mut failures = Vec::new();
    // The RPCs another group defines keep their names here, where the group re-exports them.
    let mut reserved = Vec::new();
    for (at, (member, problem)) in group.members.iter().zip(group.problems).enumerate() {
        if problem.is_some() {
            continue;
        }
        let rpc = &rpcs[member.rpc];
        let rpc_type = codegen::pascal_case(&rpc.tag);
        if homes[member.rpc] != Some(group.index) {
            reserved.push(rpc_type.clone());
        } else {
            // An inline struct or union payload is the RPC's own type; anything else is wrapped.
            let payload = part(rpc.payload, rpc_type.clone());
            let success = part(rpc.success, format!("{rpc_type}Success"));
            let error = part(rpc.error, format!("{rpc_type}Error"));
            defined.push((member.rpc, rpc_type.clone(), payload, success, error));
        }
        if let Some(failure) = part(member.failure, format!("{rpc_type}Failure")) {
            failures.push((at, format!("{rpc_type}Failure"), failure));
        }
    }
    document.representations = roots;
    let codegen::Types {
        module,
        types: rust,
        items,
    } = codegen::generate_types(document, &names, paths, &reserved)
        .map_err(|errors| join_errors(&errors))?;
    let mut code = module
        .split_once('\n')
        .map_or("", |(_, rest)| rest)
        .to_string();
    let mut taken: HashSet<String> = items.iter().flatten().cloned().collect();
    let mut brought = HashMap::new();
    for (rpc, rpc_type, payload, success, error) in defined {
        let ty = |part: Option<usize>, empty: &str| {
            part.map_or(empty.to_string(), |at| rust[at].clone())
        };
        match payload {
            None => code.push_str(&format!(
                "\n#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, {SERDE}::Serialize, {SERDE}::Deserialize)]\n#[serde(crate = {SERDE:?})]\npub struct {rpc_type};\n"
            )),
            Some(at) if rust[at] != rpc_type => code.push_str(&format!(
                "\n#[derive(Clone, Debug, PartialEq, {SERDE}::Serialize, {SERDE}::Deserialize)]\n#[serde(crate = {SERDE:?}, transparent)]\npub struct {rpc_type}(#[serde(with = \"::rsfx::schema::codec::checked\")] pub {});\n",
                rust[at]
            )),
            Some(_) => {}
        }
        let kind = match rpcs[rpc].stream {
            true => "Streaming",
            false => "Unary",
        };
        // A Rust type's serde runs none of its schema's checks, so each part crosses through its
        // schema.
        let mut checks = String::new();
        if success.is_some() {
            checks.push_str("\n    fn encode_success(value: &Self::Success) -> ::std::result::Result<::rsfx::schema::codec::Value, ::rsfx::schema::SchemaError> {\n        ::rsfx::schema::encode(value)\n    }\n\n    fn decode_success(json: ::rsfx::schema::codec::Value) -> ::std::result::Result<Self::Success, ::rsfx::schema::SchemaError> {\n        ::rsfx::schema::decode(json)\n    }\n");
        }
        if error.is_some() {
            checks.push_str("\n    fn encode_error(error: &Self::Error) -> ::std::result::Result<::rsfx::schema::codec::Value, ::rsfx::schema::SchemaError> {\n        ::rsfx::schema::encode(error)\n    }\n\n    fn decode_error(json: ::rsfx::schema::codec::Value) -> ::std::result::Result<Self::Error, ::rsfx::schema::SchemaError> {\n        ::rsfx::schema::decode(json)\n    }\n");
        }
        let _ = write!(
            code,
            "\nimpl ::rsfx::rpc::Rpc for {rpc_type} {{\n    const TAG: &'static str = {:?};\n    type Kind = ::rsfx::rpc::{kind};\n    type Success = {};\n    type Error = {};\n{checks}}}\n",
            rpcs[rpc].tag,
            ty(success, "()"),
            ty(error, "::rsfx::Never"),
        );
        let mut names = vec![rpc_type];
        for at in [payload, success, error].into_iter().flatten() {
            for item in &items[at] {
                if !names.contains(item) {
                    names.push(item.clone());
                }
            }
        }
        taken.extend(names.iter().cloned());
        brought.insert(rpc, names);
    }
    // A failure that is no item of its own gets its name as an alias, so every group's module
    // spells a member's failure the same way.
    let mut named_failures = HashMap::new();
    for (at, name, root) in failures {
        if rust[root] != name {
            let _ = write!(code, "\npub type {name} = {};\n", rust[root]);
            taken.insert(name.clone());
        }
        named_failures.insert(at, format!("{}::{name}", group.module));
    }
    Ok(Definitions {
        code,
        names: brought,
        taken,
        failures: named_failures,
    })
}

/// An RPC group as Rust: a module holding the RPCs it defines and re-exports of the ones another
/// group defines, then the group struct listing them. An RPC with a problem is a placeholder, and
/// the group lists it as unusable, so a server for the group never builds. `shared` gives the
/// module and items of an RPC another group defines; `includes` the other groups this one holds.
fn group_source(
    name: &str,
    group: &Group,
    defined: &Definitions,
    rpcs: &[RpcItem],
    from: &str,
    shared: &dyn Fn(usize) -> Option<(String, Vec<String>)>,
    includes: &[String],
) -> String {
    let mut body = defined.code.clone();
    let mut taken = defined.taken.clone();
    let mut members = Vec::new();
    let mut unusable = Vec::new();
    for (at, (member, problem)) in group.members.iter().zip(group.problems).enumerate() {
        let tag = &rpcs[member.rpc].tag;
        let own = codegen::pascal_case(tag);
        let reexport = match problem {
            Some(problem) => Err(problem.clone()),
            None if defined.names.contains_key(&member.rpc) => Ok(None),
            None if taken.contains(&own) => Err(format!(
                "the RPC `{tag}` needs the Rust name `{own}`, which another item of this group takes. Fix: rename the tag"
            )),
            None => shared(member.rpc)
                .map(Some)
                .ok_or_else(|| format!("the group that defines RPC `{tag}` cannot be generated")),
        };
        match reexport {
            Err(problem) => {
                if let Some(name) = rpc_type(tag)
                    && taken.insert(name.clone())
                {
                    let _ = write!(body, "\n{}", placeholder(&name, from, &problem));
                }
                unusable.push(format!("{tag:?} => {problem:?}"));
                continue;
            }
            Ok(Some((module, names))) => {
                let fresh: Vec<String> = names
                    .into_iter()
                    .filter(|name| taken.insert(name.clone()))
                    .collect();
                // Braces around one name trip `unused_import_braces` in a crate that holds this.
                match &fresh[..] {
                    [] => {}
                    [one] => {
                        let _ = writeln!(body, "\npub use {module}::{one};");
                    }
                    _ => {
                        let _ = writeln!(body, "\npub use {module}::{{{}}};", fresh.join(", "));
                    }
                }
            }
            Ok(None) => {}
        }
        let mut entry = match defined.failures.get(&at) {
            Some(failure) => format!("{}::{own} => {failure}", group.module),
            None => format!("{}::{own}", group.module),
        };
        if !member.middleware.is_empty() || !member.annotations.is_empty() {
            let middleware: Vec<String> = member
                .middleware
                .iter()
                .map(|key| format!("{key:?}"))
                .collect();
            let annotations: Vec<String> = member
                .annotations
                .iter()
                .map(|(key, value)| format!("{key:?}: {:?}", value.to_string()))
                .collect();
            let _ = write!(
                entry,
                " [{}] {{ {} }}",
                middleware.join(", "),
                annotations.join(", ")
            );
        }
        members.push(entry);
    }
    // The generator's `#![allow]` opens the module.
    let body = indent(&body);
    let unusable = match unusable.is_empty() {
        true => String::new(),
        false => format!(" unusable {{ {} }}", unusable.join(", ")),
    };
    let members = match members.is_empty() {
        true => "{}".to_string(),
        false => format!("{{ {} }}", members.join(", ")),
    };
    let mut out = format!(
        "pub mod {} {{\n{body}}}\n\n::rsfx::rpc::rpc_group!(pub struct {name} {members}{unusable});\n",
        group.module
    );
    for included in includes {
        let _ = writeln!(
            out,
            "impl ::rsfx::rpc::Includes<{included}> for {name} {{}}"
        );
    }
    out
}

/// An `RpcMiddleware.Service` as Rust: a unit struct implementing `MiddlewareKey`, which a server
/// provides an implementation for. Its error is the Rust type of its error schema; one that
/// needs an item of its own gets it in a module named after the middleware.
fn middleware(
    name: &str,
    key: &str,
    error: Option<usize>,
    representations: &[Representation],
    document: &mut MultiDocument,
    paths: &HashMap<String, String>,
) -> Result<String, String> {
    let own = codegen::pascal_case(name);
    let mut code = String::new();
    let error = match error {
        None => "::rsfx::Never".to_string(),
        Some(error) => {
            document.representations = vec![representations[error].clone()];
            let reserved = ["Error".to_string()];
            let codegen::Types {
                module,
                types,
                items,
            } = codegen::generate_types(document, &[format!("{own}Error")], paths, &reserved)
                .map_err(|errors| join_errors(&errors))?;
            match items[0].is_empty() {
                true => types[0].clone(),
                false => {
                    let module_name = module_name(name);
                    let body = module.split_once('\n').map_or("", |(_, rest)| rest);
                    let body = format!("{body}\npub type Error = {};\n", types[0]);
                    let _ = write!(code, "pub mod {module_name} {{\n{}}}\n\n", indent(&body));
                    format!("{module_name}::Error")
                }
            }
        }
    };
    let doc = format!(
        "The key of the middleware `{key}`. A server provides it with `RpcServerBuilder::provide`."
    );
    let _ = write!(
        code,
        "#[doc = {doc:?}]\npub struct {own};\n\nimpl ::rsfx::rpc::MiddlewareKey for {own} {{\n    const KEY: &'static str = {key:?};\n    type Error = {error};\n}}\n"
    );
    Ok(code)
}

/// A `Workflow.make` as Rust: `rsfx::workflow::Workflow` for its payload type, when `rsfx`'s
/// `workflow` feature is on. A success or error that needs an item of its own gets it in a module
/// named after the workflow.
fn workflow_impl(
    name: &str,
    workflow: &WorkflowItem,
    representations: &[Representation],
    document: &mut MultiDocument,
    paths: &HashMap<String, String>,
) -> Result<String, String> {
    let own = codegen::pascal_case(name);
    let parts: Vec<(&str, usize)> = [("Success", workflow.success), ("Error", workflow.error)]
        .into_iter()
        .filter_map(|(part, at)| Some((part, at?)))
        .collect();
    document.representations = parts
        .iter()
        .map(|(_, at)| representations[*at].clone())
        .collect();
    let names: Vec<String> = parts
        .iter()
        .map(|(part, _)| format!("{own}{part}"))
        .collect();
    let reserved = ["Success".to_string(), "Error".to_string()];
    let codegen::Types {
        module,
        types,
        items,
    } = codegen::generate_types(document, &names, paths, &reserved)
        .map_err(|errors| join_errors(&errors))?;
    let module_name = module_name(name);
    let mut code = String::new();
    let mut part_types = HashMap::from([
        ("Success", "()".to_string()),
        ("Error", "::rsfx::Never".to_string()),
    ]);
    if items.iter().any(|item| !item.is_empty()) {
        let mut body = module
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .to_string();
        for ((part, _), rust) in parts.iter().zip(&types) {
            let _ = writeln!(body, "pub type {part} = {rust};");
            part_types.insert(part, format!("{module_name}::{part}"));
        }
        let _ = write!(code, "pub mod {module_name} {{\n{}}}\n\n", indent(&body));
    } else {
        for ((part, _), rust) in parts.iter().zip(types) {
            part_types.insert(part, rust);
        }
    }
    let annotations: Vec<String> = workflow
        .annotations
        .iter()
        .map(|(key, value)| format!("({key:?}, {:?})", value.to_string()))
        .collect();
    let _ = writeln!(
        code,
        "::rsfx::__workflow!({own}, {:?}, {}, {}, [{}]);",
        workflow.tag,
        part_types["Success"],
        part_types["Error"],
        annotations.join(", ")
    );
    Ok(code)
}

// ---------------------------------------------------------------- HTTP APIs

/// An endpoint's parts, each with the suffix of the Rust type it gets when it needs an item.
fn endpoint_parts(endpoint: &EndpointItem) -> [(&'static str, Option<usize>); 7] {
    [
        ("Params", endpoint.params),
        ("Query", endpoint.query),
        ("Headers", endpoint.headers),
        (
            "Payload",
            endpoint
                .payload
                .as_ref()
                .and_then(PayloadItem::representation),
        ),
        ("Success", endpoint.success.representation),
        ("SuccessHeaders", endpoint.success.headers),
        ("Error", endpoint.error),
    ]
}

/// For each group, why it has no Rust module: a name Rust cannot use, or one another group needs
/// too. A top-level group has no module of its own.
fn group_problems(groups: &[GroupItem]) -> Vec<Option<String>> {
    let mut modules: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut problems: Vec<Option<String>> = groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            if group.top_level {
                return None;
            }
            let module = module_name(&group.identifier);
            modules.entry(module.clone()).or_default().push(index);
            (module == "_").then(|| {
                format!(
                    "the group `{}` has no Rust module name. Fix: give the group a name with a letter in it",
                    group.identifier
                )
            })
        })
        .collect();
    for users in modules.values().filter(|users| users.len() > 1) {
        let names: Vec<String> = users
            .iter()
            .map(|&user| format!("`{}`", groups[user].identifier))
            .collect();
        let problem = format!(
            "the groups {} all need the Rust module `{}`. Fix: rename all but one of them",
            names.join(", "),
            module_name(&groups[users[0]].identifier)
        );
        for &user in users {
            problems[user] = Some(problem.clone());
        }
    }
    problems
}

/// For each endpoint of each group, why its name gives it no Rust items of its own. Each group
/// is a module, except top-level groups, which share the API's module, as their endpoints share
/// the root of Effect's client.
fn endpoint_name_problems(groups: &[GroupItem]) -> Vec<Vec<Option<String>>> {
    let mut problems: Vec<Vec<Option<String>>> = groups
        .iter()
        .map(|group| vec![None; group.endpoints.len()])
        .collect();
    for (group, problem) in group_problems(groups).into_iter().enumerate() {
        if problem.is_some() {
            problems[group].fill(problem);
        }
    }
    // The items and methods each module's endpoints need, by module.
    // A module (`None` for the API's own) and a name in it.
    type Claim = (Option<usize>, String);
    let mut needs: BTreeMap<Claim, Vec<(usize, usize)>> = BTreeMap::new();
    for (index, group) in groups.iter().enumerate() {
        let unit = (!group.top_level).then_some(index);
        for (at, endpoint) in group.endpoints.iter().enumerate() {
            let Some(name) = rpc_type(&endpoint.name).filter(|name| name != "Client") else {
                problems[index][at].get_or_insert_with(|| {
                    format!(
                        "the endpoint `{}` would be the Rust type `{}`, which Rust cannot use. Fix: rename the endpoint",
                        endpoint.name,
                        codegen::pascal_case(&endpoint.name)
                    )
                });
                continue;
            };
            let method = module_name(&endpoint.name);
            if method == "new" {
                problems[index][at].get_or_insert_with(|| {
                    format!(
                        "the endpoint `{}` would be the method `new`, which the client's constructor has. Fix: rename the endpoint",
                        endpoint.name
                    )
                });
                continue;
            }
            let mut claims = vec![format!("fn {method}")];
            for suffix in [
                "", "Params", "Query", "Headers", "Payload", "Success", "Error",
            ] {
                claims.push(format!("{name}{suffix}"));
            }
            for claim in claims {
                needs.entry((unit, claim)).or_default().push((index, at));
            }
        }
    }
    for ((_, claim), users) in needs.into_iter().filter(|(_, users)| users.len() > 1) {
        let names: Vec<String> = users
            .iter()
            .map(|&(group, at)| format!("`{}`", groups[group].endpoints[at].name))
            .collect();
        let claim = claim.strip_prefix("fn ").map_or_else(
            || format!("the Rust name `{claim}`"),
            |method| format!("the method `{method}`"),
        );
        let problem = format!(
            "the endpoints {} all need {claim}. Fix: rename all but one of them",
            names.join(", ")
        );
        for (group, at) in users {
            problems[group][at].get_or_insert_with(|| problem.clone());
        }
    }
    problems
}

/// What one module of an HTTP API defines: its types, an endpoint type for each endpoint, and the
/// methods of its client.
struct EndpointModule {
    code: String,
    methods: String,
    /// The Rust type of each endpoint it defines.
    endpoints: Vec<String>,
}

/// The endpoints of one module. An endpoint with a problem is a placeholder that fails where it
/// is named. Schemas they name are already Rust types at `paths`.
fn endpoint_module(
    endpoints: &[(&EndpointItem, &Option<String>)],
    transport: &str,
    reserved: &[String],
    representations: &[Representation],
    document: &mut MultiDocument,
    paths: &HashMap<String, String>,
    from: &str,
) -> Result<EndpointModule, String> {
    let mut names = Vec::new();
    let mut roots = Vec::new();
    let reserved_before = reserved.to_vec();
    let mut reserved = reserved.to_vec();
    // Each usable endpoint's type, and the index among `roots` of each of its parts.
    let mut usable = Vec::new();
    for (endpoint, problem) in endpoints {
        let Some(ty) = rpc_type(&endpoint.name) else {
            continue;
        };
        reserved.push(ty.clone());
        if problem.is_some() {
            continue;
        }
        let parts = endpoint_parts(endpoint).map(|(suffix, representation)| {
            representation.map(|representation| {
                names.push(format!("{ty}{suffix}"));
                roots.push(representations[representation].clone());
                roots.len() - 1
            })
        });
        usable.push((*endpoint, ty, parts));
    }
    document.representations = roots;
    let codegen::Types { module, types, .. } =
        codegen::generate_types(document, &names, paths, &reserved)
            .map_err(|errors| join_errors(&errors))?;
    let mut code = module
        .split_once('\n')
        .map_or("", |(_, rest)| rest)
        .to_string();
    // One placeholder per name: endpoints whose names meet in Rust share it, and a name the
    // module already uses gets none.
    let mut placed: HashSet<String> = reserved_before.into_iter().collect();
    for (endpoint, problem) in endpoints {
        if let (Some(problem), Some(ty)) = (problem, rpc_type(&endpoint.name))
            && placed.insert(ty.clone())
        {
            let _ = write!(code, "\n{}", placeholder(&ty, from, problem));
        }
    }
    let api = "::rsfx::http_api";
    let mut methods = String::new();
    let mut defined = Vec::new();
    for (
        endpoint,
        ty,
        [
            params,
            query,
            headers,
            payload,
            success,
            success_headers,
            error,
        ],
    ) in usable
    {
        let part = |at: Option<usize>| at.map_or("()".to_string(), |at| types[at].clone());
        let payload_type = match (&endpoint.payload, payload) {
            (Some(PayloadItem::Form { .. }), Some(at)) => format!("{api}::Form<{}>", types[at]),
            (Some(PayloadItem::Uint8array), _) => format!("{api}::Binary"),
            (Some(PayloadItem::Text), _) => format!("{api}::Text"),
            (Some(PayloadItem::Stream { max_bytes: None }), _) => format!("{api}::ByteStream"),
            (
                Some(PayloadItem::Stream {
                    max_bytes: Some(max),
                }),
                _,
            ) => {
                format!("{api}::ByteStream<200, {max}>")
            }
            (_, Some(at)) => format!("{api}::Json<{}>", types[at]),
            _ => "()".to_string(),
        };
        let status = endpoint.success.status;
        // The success's wire type, what the client returns, and the pattern and expression that
        // take one to the other.
        let (wire, value, pattern, expression) = match (endpoint.success.encoding, success) {
            (SuccessEncoding::Stream, _) => (
                format!("{api}::ByteStream<{status}>"),
                format!("{api}::Body"),
                format!("{api}::ByteStream(body)"),
                "body",
            ),
            (SuccessEncoding::Uint8array, _) => (
                format!("{api}::Binary<{status}>"),
                format!("{api}::Bytes"),
                format!("{api}::Binary(bytes)"),
                "bytes",
            ),
            (SuccessEncoding::Text, _) => (
                format!("{api}::Text<{status}>"),
                "::std::string::String".to_string(),
                format!("{api}::Text(text)"),
                "text",
            ),
            (SuccessEncoding::Json, Some(_)) => (
                format!("{api}::Json<{ty}Success, {status}>"),
                format!("{ty}Success"),
                format!("{api}::Json(value)"),
                "value",
            ),
            (SuccessEncoding::Json, None) if status == 204 => {
                ("()".to_string(), "()".to_string(), "()".to_string(), "()")
            }
            (SuccessEncoding::Json, None) => (
                format!("{api}::Empty<{status}>"),
                "()".to_string(),
                "_".to_string(),
                "()",
            ),
        };
        let (success_type, returned, unwrap) = match success_headers {
            Some(at) => {
                let headers = &types[at];
                (
                    format!("{api}::WithHeaders<{wire}, {headers}>"),
                    format!("{api}::WithHeaders<{value}, {headers}>"),
                    format!(
                        ".map(|{api}::WithHeaders {{ body: {pattern}, headers }}| {api}::WithHeaders {{ body: {expression}, headers }})"
                    ),
                )
            }
            None if pattern == expression => (wire, value, String::new()),
            None => (wire, value, format!(".map(|{pattern}| {expression})")),
        };
        let (error_type, error_fns) = match error {
            Some(_) => {
                let cases: Vec<String> = endpoint
                    .errors
                    .iter()
                    .map(|case| {
                        format!(
                            "{api}::http_api_error::ErrorCase {{ status: {}, tag: {:?}, empty: {:?} }}",
                            case.status, case.tag, case.empty
                        )
                    })
                    .collect();
                let cases = format!(
                    "\n        const CASES: &[{api}::http_api_error::ErrorCase] = &[{}];",
                    cases.join(", ")
                );
                (
                    format!("{ty}Error"),
                    format!(
                        "    fn error_response(error: Self::Error) -> {api}::http_api_error::Response {{{cases}\n        {api}::http_api_error::error_response(CASES, &error)\n    }}\n\n    fn error_from_response(status: {api}::StatusCode, body: &[u8]) -> ::std::option::Option<Self::Error> {{{cases}\n        {api}::http_api_error::error_from_response(CASES, status, body)\n    }}\n"
                    ),
                )
            }
            None => (
                "::rsfx::Never".to_string(),
                format!(
                    "    fn error_response(error: Self::Error) -> {api}::http_api_error::Response {{\n        match error {{}}\n    }}\n\n    fn error_from_response(_: {api}::StatusCode, _: &[u8]) -> ::std::option::Option<Self::Error> {{\n        ::std::option::Option::None\n    }}\n"
                ),
            ),
        };
        // Every success and error has a name here, though its schema may not be exported.
        for (suffix, at) in [
            ("Success", success),
            ("SuccessHeaders", success_headers),
            ("Error", error),
        ] {
            if let Some(at) = at.filter(|&at| types[at] != format!("{ty}{suffix}")) {
                let _ = write!(code, "\npub type {ty}{suffix} = {};\n", types[at]);
            }
        }
        let content_type = endpoint.success.content_type.as_ref().map_or(String::new(), |own| {
            format!(
                "    const SUCCESS_CONTENT_TYPE: ::std::option::Option<&'static str> = ::std::option::Option::Some({own:?});\n"
            )
        });
        let doc = format!(
            "`{} {}`, the endpoint `{}`.",
            endpoint.method, endpoint.path, endpoint.name
        );
        let _ = write!(
            code,
            "\n#[doc = {doc:?}]\n#[derive(Clone, Copy, Debug, Default)]\npub struct {ty};\n\nimpl {api}::HttpApiEndpoint for {ty} {{\n    const NAME: &'static str = {:?};\n    const METHOD: {api}::Method = {api}::Method::{};\n    const PATH: &'static str = {:?};\n    type Params = {};\n    type Query = {};\n    type Headers = {};\n    type Payload = {payload_type};\n    type Success = {success_type};\n    type Error = {error_type};\n{content_type}\n{error_fns}}}\n",
            endpoint.name,
            endpoint.method,
            endpoint.path,
            part(params),
            part(query),
            part(headers),
        );
        let mut arguments = Vec::new();
        let mut request = Vec::new();
        for (name, at) in [("params", params), ("query", query), ("headers", headers)] {
            match at {
                Some(at) => {
                    arguments.push(format!("{name}: {}", types[at]));
                    request.push(name.to_string());
                }
                None => request.push("()".to_string()),
            }
        }
        let (argument, wrapper) = match (&endpoint.payload, payload) {
            (Some(PayloadItem::Stream { .. }), _) => (format!("{api}::Body"), "ByteStream"),
            (Some(PayloadItem::Uint8array), _) => (format!("{api}::Bytes"), "Binary"),
            (Some(PayloadItem::Text), _) => ("::std::string::String".to_string(), "Text"),
            (Some(PayloadItem::Form { .. }), Some(at)) => (types[at].clone(), "Form"),
            (_, Some(at)) => (types[at].clone(), "Json"),
            _ => (String::new(), ""),
        };
        if wrapper.is_empty() {
            request.push("()".to_string());
        } else {
            arguments.push(format!("payload: {argument}"));
            request.push(format!("{api}::{wrapper}(payload)"));
        }
        let _ = write!(
            methods,
            "\n    #[doc = {doc:?}]\n    pub async fn {}(&self{}) -> ::std::result::Result<{returned}, {api}::ClientError<{error_type}>> {{\n        self.{transport}.call({ty}, {api}::Request::new({})).await{unwrap}\n    }}\n",
            module_name(&endpoint.name),
            arguments
                .iter()
                .map(|argument| format!(", {argument}"))
                .collect::<String>(),
            request.join(", "),
        );
        defined.push(ty);
    }
    Ok(EndpointModule {
        code,
        methods,
        endpoints: defined,
    })
}

/// An `HttpApi` as Rust: a module holding a module per group, each with its endpoint types and a
/// client, and a struct whose `api()` a server builds from and whose `client()` calls it.
/// Top-level groups live in the module itself, as their endpoints sit at the root of Effect's
/// client. `api()` fails where it is used while an endpoint has a problem: a server for the API
/// would not serve it.
#[allow(clippy::too_many_arguments)]
fn http_api(
    name: &str,
    identifier: &str,
    groups: &[GroupItem],
    problems: &[Vec<Option<String>>],
    representations: &[Representation],
    document: &mut MultiDocument,
    paths: &HashMap<String, String>,
    from: &str,
) -> Result<String, String> {
    let api = "::rsfx::http_api";
    let own = codegen::pascal_case(name);
    let module = module_name(name);
    let endpoints_of = |group: usize| -> Vec<(&EndpointItem, &Option<String>)> {
        groups[group]
            .endpoints
            .iter()
            .zip(&problems[group])
            .collect()
    };
    let group_problems = group_problems(groups);
    let mut body = String::new();
    let mut fields = Vec::new();
    let mut declared = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        if group.top_level || group_problems[index].is_some() {
            continue;
        }
        let group_module = module_name(&group.identifier);
        let defined = endpoint_module(
            &endpoints_of(index),
            "http",
            &["Client".to_string()],
            representations,
            document,
            paths,
            from,
        )?;
        let doc = format!("A client of the group `{}`.", group.identifier);
        // A group whose every endpoint is a placeholder has no method to read `http`.
        let unread = match defined.methods.is_empty() {
            true => "#[allow(dead_code)]\n    ",
            false => "",
        };
        let inner = format!(
            "{}\n#[doc = {doc:?}]\n#[derive(Clone)]\npub struct Client {{\n    {unread}http: {api}::HttpApiClient,\n}}\n\nimpl Client {{\n    pub fn new(http: {api}::HttpApiClient) -> Self {{\n        Self {{ http }}\n    }}\n{}}}\n",
            defined.code, defined.methods
        );
        let _ = write!(body, "\npub mod {group_module} {{\n{}}}\n", indent(&inner));
        fields.push(group_module.clone());
        declared.push((group, Some(group_module.clone()), defined.endpoints));
    }
    let top: Vec<(&EndpointItem, &Option<String>)> = (0..groups.len())
        .filter(|&index| groups[index].top_level)
        .flat_map(endpoints_of)
        .collect();
    // The transport's field, which a group named `http` would otherwise share. No group's module
    // ends in `_` but `crate_`, `self_` and `super_`.
    let transport = match fields.iter().any(|field| field == "http") {
        true => "http_",
        false => "http",
    };
    let defined = endpoint_module(
        &top,
        transport,
        &["Client".to_string()],
        representations,
        document,
        paths,
        from,
    )?;
    let root_code = defined.code;
    let root_methods = defined.methods;
    // Each top-level group's endpoint types, in its order.
    for group in groups.iter().filter(|group| group.top_level) {
        let types: Vec<String> = group
            .endpoints
            .iter()
            .filter_map(|endpoint| rpc_type(&endpoint.name))
            .filter(|ty| defined.endpoints.contains(ty))
            .collect();
        declared.push((group, None, types));
    }
    declared.sort_by_key(|(group, ..)| groups.iter().position(|other| std::ptr::eq(other, *group)));
    let http_field = match root_methods.is_empty() {
        true => String::new(),
        false => format!("    {transport}: {api}::HttpApiClient,\n"),
    };
    let mut struct_fields = http_field;
    let mut inits: Vec<String> = Vec::new();
    for field in &fields {
        let _ = writeln!(struct_fields, "    pub {field}: {field}::Client,");
        inits.push(format!("{field}: {field}::Client::new(http.clone())"));
    }
    if !root_methods.is_empty() {
        inits.push(format!("{transport}: http"));
    }
    let unused = match root_methods.is_empty() && fields.is_empty() {
        true => "_http",
        false => "http",
    };
    let doc = format!("A client of `{identifier}`, as `HttpApiClient.make` builds it.");
    let client = format!(
        "\n#[doc = {doc:?}]\n#[derive(Clone)]\npub struct Client {{\n{struct_fields}}}\n\nimpl Client {{\n    pub fn new({unused}: {api}::HttpApiClient) -> Self {{\n        Self {{ {} }}\n    }}\n{root_methods}}}\n",
        inits.join(", ")
    );
    let inner = format!("{root_code}{body}{client}");
    let mut groups_code = String::new();
    for (group, group_module, types) in &declared {
        let _ = write!(
            groups_code,
            "\n            .add({api}::HttpApiGroup::new({:?})",
            group.identifier
        );
        if group.top_level {
            groups_code.push_str(".top_level()");
        }
        for ty in types {
            let path = match group_module {
                Some(group_module) => format!("{module}::{group_module}::{ty}"),
                None => format!("{module}::{ty}"),
            };
            let _ = write!(
                groups_code,
                "\n                .add({api}::endpoint::<{path}>())"
            );
        }
        groups_code.push(')');
    }
    let mut unusable: Vec<&str> = Vec::new();
    for problem in group_problems
        .iter()
        .chain(problems.iter().flatten())
        .flatten()
    {
        if !unusable.contains(&problem.as_str()) {
            unusable.push(problem);
        }
    }
    let (bound, guard) = match unusable.is_empty() {
        true => (String::new(), String::new()),
        false => {
            let trait_name = format!("{own}CannotServe");
            let subject = format!("`{own}` from `{from}` cannot be served from Rust");
            (
                format!(" where for<'a> &'a (): {trait_name}"),
                format!("{}\n", unmet(&trait_name, &subject, &unusable.join("; "))),
            )
        }
    };
    let doc = format!(
        "The HTTP API `{identifier}`. Serve it with `HttpApiBuilder::new({own}::api())`, call it with `{own}::client`."
    );
    Ok(format!(
        "::rsfx::__http_api!({own} {module} {{\npub mod {module} {{\n{}}}\n\n{guard}#[doc = {doc:?}]\npub struct {own};\n\nimpl {own} {{\n    pub fn api() -> {api}::HttpApi{bound} {{\n        {api}::HttpApi::new({identifier:?}){groups_code}\n    }}\n\n    pub fn client(http: {api}::HttpApiClient) -> {module}::Client {{\n        {module}::Client::new(http)\n    }}\n}}\n}});\n",
        indent(&inner)
    ))
}

/// serde as `rsfx` re-exports it, so a crate that holds generated code needs no serde of its own.
const SERDE: &str = "::rsfx::schema::codec::serde";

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

/// The annotations a JSON node's mark would be in: its own, or those of the reference it names.
fn mark_of<'a>(
    node: &'a serde_json::Map<String, Value>,
    references: &'a serde_json::Map<String, Value>,
) -> Option<&'a serde_json::Map<String, Value>> {
    let annotations = |node: &'a Value| node.get("annotations")?.as_object();
    match node.get("$ref").and_then(Value::as_str) {
        Some(reference) => annotations(references.get(reference)?),
        None => node.get("annotations")?.as_object(),
    }
}

/// The Rust type a JSON node is: [`RUST_TYPE`] on it, or on the reference it names. A generic one
/// ([`RUST_PARAMETERS`]) is not, since its parameters are generated: see [`generic_crate_of`].
fn rust_type_of<'a>(
    node: &'a serde_json::Map<String, Value>,
    references: &'a serde_json::Map<String, Value>,
) -> Option<&'a str> {
    let mark = mark_of(node, references)?;
    let path = mark.get(RUST_TYPE)?.as_str()?;
    (path.contains("::") && !mark.contains_key(RUST_PARAMETERS)).then_some(path)
}

/// The crate of the generic Rust type a JSON node is, unless it is `rsfx`'s, which code anywhere
/// can name.
fn generic_crate_of<'a>(
    node: &'a serde_json::Map<String, Value>,
    references: &'a serde_json::Map<String, Value>,
) -> Option<&'a str> {
    let mark = mark_of(node, references)?;
    let (krate, _) = mark.get(RUST_TYPE)?.as_str()?.split_once("::")?;
    (mark.contains_key(RUST_PARAMETERS) && krate != "rsfx").then_some(krate)
}

/// Whether a representation names a Rust type, following references.
fn names_rust_type(root: &Value, references: &serde_json::Map<String, Value>) -> bool {
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map)
                if rust_type_of(map, references).is_some()
                    || generic_crate_of(map, references).is_some() =>
            {
                return true;
            }
            Value::Object(map) => match map.get("$ref").and_then(Value::as_str) {
                Some(reference) => {
                    if seen.insert(reference)
                        && let Some(target) = references.get(reference)
                    {
                        stack.push(target);
                    }
                }
                None => stack.extend(map.values()),
            },
            Value::Array(values) => stack.extend(values),
            _ => {}
        }
    }
    false
}

/// The crates of the Rust types a representation names, and the references it names, without
/// following them.
fn layer(
    root: &Value,
    references: &serde_json::Map<String, Value>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut crates, mut named) = (BTreeSet::new(), BTreeSet::new());
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                if let Some(krate) = generic_crate_of(map, references) {
                    crates.insert(krate.to_string());
                }
                if let Some(path) = rust_type_of(map, references) {
                    crates.insert(path.split("::").next().unwrap_or(path).to_string());
                } else if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    named.insert(reference.to_string());
                } else {
                    stack.extend(map.values());
                }
            }
            Value::Array(values) => stack.extend(values),
            _ => {}
        }
    }
    (crates, named)
}

/// What [`plan`] decides for an item, or for a reference no item exports.
#[derive(Clone, Debug)]
enum Placed {
    /// Its code lives in `rsfx` (`None`) or in a crate, in [`Config::crates`].
    At(Option<usize>),
    /// It names Rust types and no crate imports it, so no crate holds it.
    Unplanned,
    /// No crate can hold it. `inherited` when that is because of something it uses.
    Failed { reason: String, inherited: bool },
}

/// Something whose code lives in one place: an item, or a reference no item exports.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Node {
    Item(usize),
    Reference(String),
}

/// Where code lives, for every item `candidates` marks and every reference they reach.
struct Plan {
    items: Vec<Placed>,
    extras: HashMap<String, Placed>,
    /// The crates each item is planned for: those that import it, or something that uses it.
    importers: Vec<BTreeSet<usize>>,
}

/// Places generated code. Code that names no Rust type lives in `rsfx`. Other code lives in the
/// lowest crate that imports it, directly or through something that uses it, and that can name
/// every crate it names: the crates of its Rust types and of the code it uses. Every other crate
/// that imports it depends on that one.
fn plan(
    world: &World,
    config: &Config,
    candidates: &[bool],
    rpc_homes: &[Option<usize>],
    rpc_problems: &HashMap<usize, Vec<Option<String>>>,
    endpoint_problems: &HashMap<usize, Vec<Vec<Option<String>>>>,
) -> Plan {
    // Each schema item's own reference.
    let mut own: HashMap<&str, usize> = HashMap::new();
    for (index, item) in world.items.iter().enumerate() {
        if let (true, ItemKind::Schema { representation, .. }) = (candidates[index], &item.kind)
            && let Some(reference) = world.representations[*representation]["$ref"].as_str()
        {
            own.entry(reference).or_insert(index);
        }
    }
    // Each node's Rust crates, and the nodes it uses.
    let mut uses: HashMap<Node, (BTreeSet<String>, BTreeSet<Node>)> = HashMap::new();
    let mut queue: Vec<Node> = (0..world.items.len())
        .filter(|&index| candidates[index])
        .map(Node::Item)
        .collect();
    while let Some(node) = queue.pop() {
        if uses.contains_key(&node) {
            continue;
        }
        let mut roots: Vec<&Value> = Vec::new();
        let mut used = BTreeSet::new();
        match &node {
            Node::Item(index) => match &world.items[*index].kind {
                ItemKind::Schema {
                    representation,
                    workflow,
                } => {
                    let json = &world.representations[*representation];
                    let definition = json["$ref"]
                        .as_str()
                        .and_then(|reference| world.references.get(reference));
                    roots.push(definition.unwrap_or(json));
                    if let Some(workflow) = workflow {
                        roots.extend(
                            [workflow.success, workflow.error]
                                .into_iter()
                                .flatten()
                                .map(|at| &world.representations[at]),
                        );
                    }
                }
                ItemKind::RpcGroup { members } => {
                    for (member, problem) in members.iter().zip(&rpc_problems[index]) {
                        if problem.is_some() {
                            continue;
                        }
                        let rpc = &world.rpcs[member.rpc];
                        let parts = [rpc.payload, rpc.success, rpc.error, member.failure];
                        roots.extend(
                            parts
                                .into_iter()
                                .flatten()
                                .map(|at| &world.representations[at]),
                        );
                        if let Some(home) = rpc_homes[member.rpc].filter(|home| home != index) {
                            used.insert(Node::Item(home));
                        }
                    }
                }
                ItemKind::Middleware { error, .. } => {
                    roots.extend(error.map(|error| &world.representations[error]));
                }
                ItemKind::HttpApi { groups, .. } => {
                    let problems = &endpoint_problems[index];
                    for (group, problems) in groups.iter().zip(problems) {
                        for (endpoint, problem) in group.endpoints.iter().zip(problems) {
                            if problem.is_none() {
                                roots.extend(
                                    endpoint_parts(endpoint)
                                        .into_iter()
                                        .filter_map(|(_, at)| at)
                                        .map(|at| &world.representations[at]),
                                );
                            }
                        }
                    }
                }
                ItemKind::Constant { .. } => {}
            },
            Node::Reference(reference) => roots.extend(world.references.get(reference)),
        }
        let mut crates = BTreeSet::new();
        for root in roots {
            let (found, named) = layer(root, &world.references);
            crates.extend(found);
            for reference in named {
                let next = match own.get(reference.as_str()) {
                    Some(&item) => Node::Item(item),
                    None => Node::Reference(reference),
                };
                if next != node {
                    used.insert(next);
                }
            }
        }
        queue.extend(used.iter().cloned());
        uses.insert(node, (crates, used));
    }

    let mut importers: HashMap<Node, BTreeSet<usize>> = HashMap::new();
    for import in &config.imports {
        for item in imported(world, import) {
            importers
                .entry(Node::Item(item))
                .or_default()
                .insert(import.krate);
        }
    }
    // A crate that imports something needs what it uses.
    loop {
        let mut changed = false;
        for (node, (_, used)) in &uses {
            let Some(from) = importers.get(node).cloned() else {
                continue;
            };
            for dependency in used {
                let to = importers.entry(dependency.clone()).or_default();
                let before = to.len();
                to.extend(&from);
                changed |= to.len() != before;
            }
        }
        if !changed {
            break;
        }
    }

    let crates = config.crates.as_deref().map_err(String::as_str);
    let listed = crates.unwrap_or_default();
    // Each crate's dependencies in the workspace, direct or not.
    let libraries: HashMap<&str, usize> = listed
        .iter()
        .enumerate()
        .filter(|(_, krate)| krate.lib)
        .map(|(index, krate)| (krate.name.as_str(), index))
        .collect();
    let below: Vec<HashSet<usize>> = (0..listed.len())
        .map(|from| {
            let mut seen = HashSet::new();
            let mut stack = vec![from];
            while let Some(at) = stack.pop() {
                for name in listed[at].names.iter().chain(listed[at].renamed.keys()) {
                    if let Some(&library) = libraries.get(name.as_str())
                        && library != from
                        && seen.insert(library)
                    {
                        stack.push(library);
                    }
                }
            }
            seen
        })
        .collect();
    let mut planner = Planner {
        world,
        uses: &uses,
        importers: &importers,
        crates,
        below: &below,
        placed: HashMap::new(),
    };
    let items = (0..world.items.len())
        .map(|index| match candidates[index] {
            true => planner.place(&Node::Item(index)),
            false => Placed::At(None),
        })
        .collect();
    let extras = uses
        .keys()
        .filter_map(|node| match node {
            Node::Reference(reference) => Some((reference.clone(), planner.place(node))),
            Node::Item(_) => None,
        })
        .collect();
    let importers = (0..world.items.len())
        .map(|index| {
            importers
                .get(&Node::Item(index))
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    Plan {
        items,
        extras,
        importers,
    }
}

struct Planner<'a> {
    world: &'a World,
    uses: &'a HashMap<Node, (BTreeSet<String>, BTreeSet<Node>)>,
    importers: &'a HashMap<Node, BTreeSet<usize>>,
    crates: Result<&'a [Crate], &'a str>,
    below: &'a [HashSet<usize>],
    placed: HashMap<Node, Placed>,
}

impl Planner<'_> {
    fn place(&mut self, node: &Node) -> Placed {
        if let Some(placed) = self.placed.get(node) {
            return placed.clone();
        }
        // Nodes in a cycle name each other, so they live in one place that names what each needs.
        let uses = self.uses;
        let cycle = self.cycle(node);
        let mut needs = BTreeSet::new();
        let mut placed = None;
        'cycle: for member in &cycle {
            let (crates, used) = &uses[member];
            needs.extend(crates.iter().cloned());
            for dependency in used
                .iter()
                .filter(|dependency| !cycle.contains(*dependency))
            {
                match self.place(dependency) {
                    Placed::At(None) => {}
                    Placed::At(Some(host)) => {
                        if let Ok(crates) = self.crates {
                            needs.insert(crates[host].name.clone());
                        }
                    }
                    Placed::Unplanned => placed = Some(Placed::Unplanned),
                    Placed::Failed { reason, inherited } => {
                        let reason = match inherited {
                            true => reason,
                            false => format!(
                                "it uses `{}`, which cannot be used in Rust: {reason}",
                                self.name(dependency)
                            ),
                        };
                        placed = Some(Placed::Failed {
                            reason,
                            inherited: true,
                        });
                        break 'cycle;
                    }
                }
            }
        }
        let placed = placed.unwrap_or_else(|| self.choose(&needs, self.importers.get(node)));
        for member in cycle {
            self.placed.insert(member, placed.clone());
        }
        placed
    }

    /// `node` and every node that both uses it and is used by it, directly or not.
    fn cycle(&self, node: &Node) -> BTreeSet<Node> {
        let mut reached = BTreeSet::new();
        let mut stack = vec![node];
        while let Some(at) = stack.pop() {
            for next in &self.uses[at].1 {
                if reached.insert(next.clone()) {
                    stack.push(next);
                }
            }
        }
        let mut cycle = BTreeSet::from([node.clone()]);
        loop {
            let before = cycle.len();
            for at in &reached {
                if self.uses[at].1.iter().any(|next| cycle.contains(next)) {
                    cycle.insert(at.clone());
                }
            }
            if cycle.len() == before {
                return cycle;
            }
        }
    }

    fn name(&self, node: &Node) -> String {
        match node {
            Node::Item(index) => self.world.items[*index].name.clone(),
            Node::Reference(reference) => reference.clone(),
        }
    }

    /// The crate that holds code naming the crates `needs`, among those that import it.
    fn choose(&self, needs: &BTreeSet<String>, importers: Option<&BTreeSet<usize>>) -> Placed {
        let failed = |reason: String| Placed::Failed {
            reason,
            inherited: false,
        };
        if needs.is_empty() {
            return Placed::At(None);
        }
        let Some(importers) = importers.filter(|importers| !importers.is_empty()) else {
            return Placed::Unplanned;
        };
        let crates = match self.crates {
            Ok(crates) => crates,
            Err(error) => {
                return failed(format!(
                    "it names Rust types, so its Rust code lives in a crate that imports it, and rsfx cannot list the workspace's crates: {error}"
                ));
            }
        };
        let quoted = |names: &mut dyn Iterator<Item = &str>| {
            names
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let can_name = |krate: usize, name: &String| {
            crates[krate].name == *name || crates[krate].names.contains(name)
        };
        let able: Vec<usize> = importers
            .iter()
            .copied()
            .filter(|&krate| needs.iter().all(|name| can_name(krate, name)))
            .collect();
        // Generated code names a crate by its own name, which a renamed dependency hides.
        let renamed = importers.iter().find_map(|&krate| {
            needs.iter().find_map(|name| {
                let alias = crates[krate].renamed.get(name)?;
                Some((krate, name, alias))
            })
        });
        if let (true, Some((krate, name, alias))) = (able.is_empty(), renamed) {
            return failed(format!(
                "its Rust code names the crate `{name}`, which `{}` renames `{alias}`, and rsfx names a crate by its own name. Fix: depend on `{name}` without renaming it in {}",
                crates[krate].name,
                crates[krate].dir.join("Cargo.toml").display()
            ));
        }
        if able.is_empty() {
            let first = *importers.first().unwrap_or(&0);
            return failed(format!(
                "its Rust code names the crates {}, so it lives in a crate that imports it and depends on them, and none does. Fix: add {} to [dependencies] in {}",
                quoted(&mut needs.iter().map(String::as_str)),
                quoted(
                    &mut needs
                        .iter()
                        .filter(|name| !can_name(first, name))
                        .map(|name| crate::resolve::package_of(name))
                ),
                crates[first].dir.join("Cargo.toml").display()
            ));
        }
        let lowest: Vec<usize> = able
            .iter()
            .copied()
            .filter(|&krate| !able.iter().any(|other| self.below[krate].contains(other)))
            .collect();
        match lowest[..] {
            [host] => Placed::At(Some(host)),
            [first, second, ..] => failed(format!(
                "the crates `{}` and `{}` both import it, and neither depends on the other, so its Rust code has no one crate to live in. Fix: import it in a crate both depend on",
                crates[first].name, crates[second].name
            )),
            // Crates that depend on each other: any of them.
            [] => Placed::At(Some(able[0])),
        }
    }
}

/// The items an `import!` names.
fn imported(world: &World, import: &Import) -> Vec<usize> {
    let Some((dir, target)) = crate::resolve::import_target(&import.specifier, &import.from) else {
        return Vec::new();
    };
    let Some(package) = world.packages.iter().position(|package| package.dir == dir) else {
        return Vec::new();
    };
    let path = match target {
        ImportTarget::Subpath(subpath) => match world.packages[package].exports.get(&subpath) {
            Some(path) => path.clone(),
            None => return Vec::new(),
        },
        ImportTarget::File(path) => path,
    };
    let Some(file) = world
        .files
        .iter()
        .find(|file| file.package == package && file.file == path)
    else {
        return Vec::new();
    };
    import
        .names
        .iter()
        .filter_map(|name| {
            file.exports.iter().find_map(|export| match export {
                Export::Item {
                    name: exported,
                    item,
                } if exported == name => Some(*item),
                _ => None,
            })
        })
        .collect()
}

/// The names of every reference a representation reaches, following references. A Rust type and
/// its insides are its own, so they are not among them.
fn reachable(root: &Value, references: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut seen = Vec::new();
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) if rust_type_of(map, references).is_some() => {}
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

/// A snake_case module name for a path segment, valid as a Rust identifier. `import!` keeps its
/// own copy for an RPC group's module, since rsfx-macros cannot depend on rsfx-core's `words`;
/// `tests/module_names.rs` checks the two agree.
pub fn module_name(segment: &str) -> String {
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

/// Rust's keywords, reserved ones and those of later editions included.
pub const KEYWORDS: &[&str] = &[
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
    fn code_lives_in_the_lowest_importer_that_names_its_crates() {
        let krate = |name: &str, lib: bool, names: &[&str]| Crate {
            name: name.into(),
            package: name.into(),
            dir: PathBuf::from(name),
            root: "src/lib.rs".into(),
            lib,
            names: names.iter().map(|name| name.to_string()).collect(),
            renamed: Default::default(),
            conditional: Default::default(),
            root_import: true,
        };
        let crates = [
            krate("engine", true, &["presence", "catalog"]),
            krate("desktop", true, &["engine", "presence", "catalog"]),
            krate("core", false, &["engine", "presence", "catalog"]),
            krate("web", false, &[]),
            Crate {
                renamed: [("presence".to_string(), "status".to_string())].into(),
                ..krate("app", false, &["engine", "status", "catalog"])
            },
        ];
        let world = World::default();
        let (uses, importers) = (HashMap::new(), HashMap::new());
        let below = [
            HashSet::new(),
            HashSet::from([0]),
            HashSet::from([0]),
            HashSet::new(),
            HashSet::from([0]),
        ];
        let planner = Planner {
            world: &world,
            uses: &uses,
            importers: &importers,
            crates: Ok(&crates),
            below: &below,
            placed: HashMap::new(),
        };
        let needs: BTreeSet<String> = ["presence".into(), "catalog".into()].into();
        let choose = |importers: &[usize]| {
            planner.choose(&needs, Some(&importers.iter().copied().collect()))
        };
        let reason = |placed: Placed| match placed {
            Placed::Failed { reason, .. } => reason,
            other => panic!("expected a failure, got {other:?}"),
        };

        assert!(matches!(choose(&[1, 0, 2, 3]), Placed::At(Some(0))));
        assert!(reason(choose(&[1, 2])).contains(
            "the crates `desktop` and `core` both import it, and neither depends on the other"
        ));
        assert!(
            reason(choose(&[3])).contains("Fix: add `catalog`, `presence` to [dependencies] in")
        );
        // A crate that renames a crate the code names cannot hold it, but can use it from another.
        assert!(
            reason(choose(&[4]))
                .contains("its Rust code names the crate `presence`, which `app` renames `status`")
        );
        assert!(matches!(choose(&[0, 4]), Placed::At(Some(0))));
        assert!(matches!(planner.choose(&needs, None), Placed::Unplanned));
        assert!(matches!(
            planner.choose(&BTreeSet::new(), None),
            Placed::At(None)
        ));
    }

    #[test]
    fn schemas_in_a_cycle_live_together() {
        let crates = [Crate {
            name: "engine".into(),
            package: "engine".into(),
            dir: PathBuf::from("engine"),
            root: "src/lib.rs".into(),
            lib: true,
            names: ["owner".to_string()].into(),
            renamed: Default::default(),
            conditional: Default::default(),
            root_import: true,
        }];
        let node = |name: &str| Node::Reference(name.into());
        let uses = HashMap::from([
            (
                node("A"),
                (["owner".to_string()].into(), [node("B")].into()),
            ),
            (node("B"), (BTreeSet::new(), [node("A")].into())),
        ]);
        let importers = HashMap::from([(node("A"), [0].into()), (node("B"), [0].into())]);
        let world = World::default();
        let below = [HashSet::new()];
        for first in ["A", "B"] {
            let mut planner = Planner {
                world: &world,
                uses: &uses,
                importers: &importers,
                crates: Ok(&crates),
                below: &below,
                placed: HashMap::new(),
            };
            planner.place(&node(first));
            for name in ["A", "B"] {
                assert!(matches!(planner.place(&node(name)), Placed::At(Some(0))));
            }
        }
    }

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
        let clash = "the RPCs `todos.get` and `todos_get` both need the Rust type `TodosGet`. Fix: rename one of the tags";
        assert_eq!(
            name_problems(&["todos.get", "todos.list", "todos_get", "Vec"]),
            [
                Some(clash.to_string()),
                None,
                Some(clash.to_string()),
                Some("the RPC `Vec` would be the Rust type `Vec`, which Rust cannot use. Fix: rename the tag".to_string()),
            ]
        );
    }

    #[test]
    fn exports_that_share_a_rust_name_or_cannot_have_one_lose_it() {
        let schema = ItemKind::Schema {
            representation: 0,
            workflow: None,
        };
        let middleware = ItemKind::Middleware {
            key: "acme/gate".into(),
            error: None,
        };
        let constant = ItemKind::Constant {
            value: serde_json::json!(1),
        };
        let clash =
            "the exports `Gate` and `gate` both need the Rust name `Gate`. Fix: rename one of them";
        let unusable = |name: &str| {
            format!("it would be `{name}` in Rust, which Rust cannot use. Fix: rename the export")
        };
        assert_eq!(
            export_name_problems(&[
                (0, "Gate", &schema),
                (0, "gate", &middleware),
                // Another file's `gate` is another module's `Gate`.
                (1, "gate", &middleware),
                (0, "Self", &middleware),
                (0, "Option", &schema),
                (0, "Option", &constant),
            ]),
            [
                Some(clash.to_string()),
                Some(clash.to_string()),
                None,
                Some(unusable("Self")),
                Some(unusable("Option")),
                None,
            ]
        );
    }

    #[test]
    fn a_middleware_key_with_a_line_break_stays_in_its_doc() {
        let mut document = MultiDocument {
            representations: Vec::new(),
            references: Default::default(),
        };
        let code = middleware(
            "Multiline",
            "acme/multi\nline",
            None,
            &[],
            &mut document,
            &HashMap::new(),
        )
        .unwrap();
        assert!(
            code.starts_with(r#"#[doc = "The key of the middleware `acme/multi\nline`."#),
            "{code}"
        );
        assert!(
            code.contains(r#"const KEY: &'static str = "acme/multi\nline";"#),
            "{code}"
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

    #[test]
    fn a_crate_that_holds_code_opens_it_in_whichever_checkout_builds_it() {
        let root = std::env::temp_dir().join("checkout");
        let cache = root.join("target").join("rsfx");
        let path = cache.join("_crates").join("todos.rs");
        let config = Config {
            packages: Vec::new(),
            missing: Vec::new(),
            cache,
            root: Some(root.clone()),
            crates: Ok(vec![Crate {
                name: "engine".into(),
                package: "engine".into(),
                dir: root.join("engine"),
                root: "src/lib.rs".into(),
                lib: true,
                names: Default::default(),
                renamed: Default::default(),
                conditional: Default::default(),
                root_import: true,
            }]),
            imports: Vec::new(),
            manifests: Vec::new(),
        };
        let hosted = [Hosted {
            krate: 0,
            files: vec![HostedFile {
                module: vec!["todos".into()],
                path: path.clone(),
                content: String::new(),
            }],
        }];
        let mut out = String::new();
        host_macro(&mut out, &config, &hosted).unwrap();
        // A full path would be the checkout's that wrote it, even in a copy of its target folder.
        assert!(!out.contains(&format!("#[path = {:?}]", path.display().to_string())));
        assert!(out.contains(&format!("#[path = {:?}]", config.macro_path(&path))));
        assert!(out.contains("$crate::__host_files!"));
    }
}

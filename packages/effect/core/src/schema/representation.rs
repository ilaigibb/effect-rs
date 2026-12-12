//! The persistent JSON form of Effect's `SchemaRepresentation` documents
//! (`SchemaRepresentation.toJsonMultiDocument` / `fromJsonMultiDocument`).
//!
//! These types serialize to exactly what Effect 4.2.0 writes and reads, so a document can cross
//! between the languages unchanged.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Free-form annotations (`identifier`, `description`, `expected`, ...).
pub type Annotations = Map<String, Value>;

/// The annotation rsfx's codegen writes for an Effect `catchDecoding` whose fallback is fixed:
/// `{ "value": <encoded fallback> }`, or `{}` when the fallback leaves an optional key out.
pub const CATCH_DECODING: &str = "rsfx/catchDecoding";

/// The annotation rsfx's codegen writes for an Effect `withDecodingDefault` or
/// `withDecodingDefaultKey` whose default is fixed: the encoded default.
pub const DECODING_DEFAULT: &str = "rsfx/decodingDefault";

/// The annotation that marks a node as a Rust type, by its path (`presence::UserStatus`): a
/// contract that holds it imports back into Rust as that type, not a copy.
pub const RUST_TYPE: &str = "rsfx/rust";

/// Beside [`RUST_TYPE`], marks the node as a generic Rust type: where in the node each type
/// parameter sits, in order. A place is a list of steps, a member or element index or a property
/// name, so `[[1, "row"], [2, "id"]]` is `MapChange<Row, Id>` for a union whose second member's
/// `row` is the row and third member's `id` the id.
pub const RUST_PARAMETERS: &str = "rsfx/rustParameters";

/// A decoding step Effect runs in JavaScript, as rsfx recorded it on a node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decoding<'a> {
    /// `catchDecoding`: a present value that fails to decode becomes this one.
    Fallback(&'a Value),
    /// `catchDecoding(() => Effect.succeedNone)`: a present value that fails leaves its key out.
    Absent,
    /// `withDecodingDefault`: a missing key decodes as this one.
    Default(&'a Value),
}

/// Named representations, keyed by their `$ref`.
pub type References = BTreeMap<String, Representation>;

/// One representation and the definitions it refers to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub representation: Representation,
    pub references: References,
}

/// Several representations sharing one table of definitions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MultiDocument {
    pub representations: Vec<Representation>,
    pub references: References,
}

/// Annotations and checks shared by every keyword node.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Keyword {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
    #[serde(default)]
    pub checks: Vec<Check>,
}

/// The structural schema representation (`SchemaRepresentation.Representation`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum Representation {
    Declaration {
        representation: RepresentationAnnotation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(rename = "typeParameters")]
        type_parameters: Vec<Representation>,
        #[serde(default)]
        checks: Vec<Check>,
    },
    Reference {
        #[serde(rename = "$ref")]
        reference: String,
    },
    Suspend {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        thunk: Box<Representation>,
    },
    Null(Keyword),
    Undefined(Keyword),
    Void(Keyword),
    Never(Keyword),
    Unknown(Keyword),
    Any(Keyword),
    String {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<Value>,
    },
    Number(Keyword),
    Boolean(Keyword),
    BigInt(Keyword),
    Symbol(Keyword),
    ObjectKeyword(Keyword),
    Literal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        literal: LiteralValue,
    },
    UniqueSymbol {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        symbol: String,
    },
    Enum {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        enums: Vec<(String, LiteralValue)>,
    },
    TemplateLiteral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        parts: Vec<Representation>,
    },
    Arrays {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        elements: Vec<Element>,
        rest: Vec<Representation>,
    },
    Objects {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        #[serde(rename = "propertySignatures")]
        property_signatures: Vec<PropertySignature>,
        #[serde(rename = "indexSignatures")]
        index_signatures: Vec<IndexSignature>,
    },
    Union {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        #[serde(default)]
        checks: Vec<Check>,
        types: Vec<Representation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<Value>,
    },
}

/// The persisted identity of a declaration or check (`{ id, payload }`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepresentationAnnotation {
    pub id: String,
    pub payload: Value,
}

/// A literal value. Effect persists it with an explicit type discriminator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum LiteralValue {
    String(String),
    Number(f64),
    /// A bigint in decimal form.
    Bigint(String),
    Boolean(bool),
}

/// A property key. Effect persists it with an explicit type discriminator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum PropertyKey {
    String(String),
    Number(serde_json::Number),
    Symbol(String),
}

impl PropertyKey {
    /// The key as it appears in a JSON object.
    pub fn as_json_key(&self) -> Cow<'_, str> {
        match self {
            Self::String(name) | Self::Symbol(name) => Cow::Borrowed(name),
            Self::Number(number) => Cow::Owned(number.to_string()),
        }
    }
}

/// A tuple element.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Element {
    #[serde(rename = "isOptional")]
    pub is_optional: bool,
    #[serde(rename = "type")]
    pub ty: Representation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
}

/// A property of an `Objects` node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertySignature {
    pub name: PropertyKey,
    #[serde(rename = "type")]
    pub ty: Representation,
    #[serde(rename = "isOptional")]
    pub is_optional: bool,
    #[serde(rename = "isMutable")]
    pub is_mutable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Annotations>,
}

/// An index signature (`Record` keys) of an `Objects` node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IndexSignature {
    pub parameter: Representation,
    #[serde(rename = "type")]
    pub ty: Representation,
}

/// A structural check (`Filter` or `FilterGroup`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum Check {
    Filter {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        representation: Option<CheckRepresentation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        aborted: bool,
    },
    FilterGroup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        representation: Option<CheckRepresentation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Annotations>,
        checks: Vec<Check>,
    },
}

/// The persisted identity of a check, with the schemas it depends on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckRepresentation {
    pub id: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schemas: Option<Vec<Representation>>,
}

impl Representation {
    /// Parses a representation from its persistent JSON, for generated code that embeds one verbatim.
    pub fn from_json(text: &str) -> Self {
        serde_json::from_str(text).expect("generated representations are valid JSON")
    }

    pub fn string() -> Self {
        Self::String {
            annotations: None,
            checks: Vec::new(),
            content: None,
        }
    }

    pub fn number() -> Self {
        Self::Number(Keyword::default())
    }

    pub fn boolean() -> Self {
        Self::Boolean(Keyword::default())
    }

    pub fn null() -> Self {
        Self::Null(Keyword::default())
    }

    pub fn undefined() -> Self {
        Self::Undefined(Keyword::default())
    }

    pub fn literal(value: LiteralValue) -> Self {
        Self::Literal {
            annotations: None,
            checks: Vec::new(),
            literal: value,
        }
    }

    pub fn string_literal(value: impl Into<String>) -> Self {
        Self::literal(LiteralValue::String(value.into()))
    }

    pub fn array(item: Representation) -> Self {
        Self::Arrays {
            annotations: None,
            checks: Vec::new(),
            elements: Vec::new(),
            rest: vec![item],
        }
    }

    pub fn tuple(items: Vec<Representation>) -> Self {
        let elements = items
            .into_iter()
            .map(|ty| Element {
                is_optional: false,
                ty,
                annotations: None,
            })
            .collect();
        Self::Arrays {
            annotations: None,
            checks: Vec::new(),
            elements,
            rest: Vec::new(),
        }
    }

    pub fn union(types: Vec<Representation>) -> Self {
        Self::Union {
            annotations: None,
            checks: Vec::new(),
            types,
            options: None,
        }
    }

    pub fn objects(property_signatures: Vec<PropertySignature>) -> Self {
        Self::Objects {
            annotations: None,
            checks: Vec::new(),
            property_signatures,
            index_signatures: Vec::new(),
        }
    }

    pub fn record(key: Representation, value: Representation) -> Self {
        Self::Objects {
            annotations: None,
            checks: Vec::new(),
            property_signatures: Vec::new(),
            index_signatures: vec![IndexSignature {
                parameter: key,
                ty: value,
            }],
        }
    }

    pub fn declaration(id: &str, type_parameters: Vec<Representation>) -> Self {
        Self::Declaration {
            representation: RepresentationAnnotation {
                id: id.into(),
                payload: Value::Null,
            },
            annotations: None,
            type_parameters,
            checks: Vec::new(),
        }
    }

    pub fn reference(name: impl Into<String>) -> Self {
        Self::Reference {
            reference: name.into(),
        }
    }

    /// The node's checks, or `None` for nodes that cannot carry checks (`Reference`).
    pub fn checks_mut(&mut self) -> Option<&mut Vec<Check>> {
        match self {
            Self::Reference { .. } => None,
            Self::Declaration { checks, .. }
            | Self::Suspend { checks, .. }
            | Self::String { checks, .. }
            | Self::Literal { checks, .. }
            | Self::UniqueSymbol { checks, .. }
            | Self::Enum { checks, .. }
            | Self::TemplateLiteral { checks, .. }
            | Self::Arrays { checks, .. }
            | Self::Objects { checks, .. }
            | Self::Union { checks, .. } => Some(checks),
            Self::Null(keyword)
            | Self::Undefined(keyword)
            | Self::Void(keyword)
            | Self::Never(keyword)
            | Self::Unknown(keyword)
            | Self::Any(keyword)
            | Self::Number(keyword)
            | Self::Boolean(keyword)
            | Self::BigInt(keyword)
            | Self::Symbol(keyword)
            | Self::ObjectKeyword(keyword) => Some(&mut keyword.checks),
        }
    }

    pub fn checks(&self) -> &[Check] {
        match self {
            Self::Reference { .. } => &[],
            Self::Declaration { checks, .. }
            | Self::Suspend { checks, .. }
            | Self::String { checks, .. }
            | Self::Literal { checks, .. }
            | Self::UniqueSymbol { checks, .. }
            | Self::Enum { checks, .. }
            | Self::TemplateLiteral { checks, .. }
            | Self::Arrays { checks, .. }
            | Self::Objects { checks, .. }
            | Self::Union { checks, .. } => checks,
            Self::Null(keyword)
            | Self::Undefined(keyword)
            | Self::Void(keyword)
            | Self::Never(keyword)
            | Self::Unknown(keyword)
            | Self::Any(keyword)
            | Self::Number(keyword)
            | Self::Boolean(keyword)
            | Self::BigInt(keyword)
            | Self::Symbol(keyword)
            | Self::ObjectKeyword(keyword) => &keyword.checks,
        }
    }

    /// Calls `visit` on the name of every reference in this node, at any depth.
    pub fn for_each_reference(&mut self, visit: &mut dyn FnMut(&mut String)) {
        fn visit_checks(checks: &mut [Check], visit: &mut dyn FnMut(&mut String)) {
            for check in checks {
                let (representation, nested) = match check {
                    Check::Filter { representation, .. } => (representation, None),
                    Check::FilterGroup {
                        representation,
                        checks,
                        ..
                    } => (representation, Some(checks)),
                };
                let schemas = representation.as_mut().and_then(|r| r.schemas.as_mut());
                for schema in schemas.into_iter().flatten() {
                    schema.for_each_reference(visit);
                }
                if let Some(nested) = nested {
                    visit_checks(nested, visit);
                }
            }
        }
        if let Some(own) = self.checks_mut() {
            visit_checks(own, visit);
        }
        match self {
            Self::Reference { reference } => visit(reference),
            Self::Declaration {
                type_parameters: children,
                ..
            }
            | Self::TemplateLiteral {
                parts: children, ..
            }
            | Self::Union {
                types: children, ..
            } => children
                .iter_mut()
                .for_each(|child| child.for_each_reference(visit)),
            Self::Suspend { thunk, .. } => thunk.for_each_reference(visit),
            Self::Arrays { elements, rest, .. } => {
                for element in elements {
                    element.ty.for_each_reference(visit);
                }
                rest.iter_mut()
                    .for_each(|item| item.for_each_reference(visit));
            }
            Self::Objects {
                property_signatures,
                index_signatures,
                ..
            } => {
                for property in property_signatures {
                    property.ty.for_each_reference(visit);
                }
                for index in index_signatures {
                    index.parameter.for_each_reference(visit);
                    index.ty.for_each_reference(visit);
                }
            }
            _ => {}
        }
    }

    pub fn annotations(&self) -> Option<&Annotations> {
        match self {
            Self::Reference { .. } => None,
            Self::Declaration { annotations, .. }
            | Self::Suspend { annotations, .. }
            | Self::String { annotations, .. }
            | Self::Literal { annotations, .. }
            | Self::UniqueSymbol { annotations, .. }
            | Self::Enum { annotations, .. }
            | Self::TemplateLiteral { annotations, .. }
            | Self::Arrays { annotations, .. }
            | Self::Objects { annotations, .. }
            | Self::Union { annotations, .. } => annotations.as_ref(),
            Self::Null(keyword)
            | Self::Undefined(keyword)
            | Self::Void(keyword)
            | Self::Never(keyword)
            | Self::Unknown(keyword)
            | Self::Any(keyword)
            | Self::Number(keyword)
            | Self::Boolean(keyword)
            | Self::BigInt(keyword)
            | Self::Symbol(keyword)
            | Self::ObjectKeyword(keyword) => keyword.annotations.as_ref(),
        }
    }

    pub fn annotations_mut(&mut self) -> Option<&mut Option<Annotations>> {
        match self {
            Self::Reference { .. } => None,
            Self::Declaration { annotations, .. }
            | Self::Suspend { annotations, .. }
            | Self::String { annotations, .. }
            | Self::Literal { annotations, .. }
            | Self::UniqueSymbol { annotations, .. }
            | Self::Enum { annotations, .. }
            | Self::TemplateLiteral { annotations, .. }
            | Self::Arrays { annotations, .. }
            | Self::Objects { annotations, .. }
            | Self::Union { annotations, .. } => Some(annotations),
            Self::Null(keyword)
            | Self::Undefined(keyword)
            | Self::Void(keyword)
            | Self::Never(keyword)
            | Self::Unknown(keyword)
            | Self::Any(keyword)
            | Self::Number(keyword)
            | Self::Boolean(keyword)
            | Self::BigInt(keyword)
            | Self::Symbol(keyword)
            | Self::ObjectKeyword(keyword) => Some(&mut keyword.annotations),
        }
    }

    /// Adds checks to this node. Fails on a `Reference`, which cannot carry checks.
    pub fn with_checks(mut self, checks: impl IntoIterator<Item = Check>) -> Result<Self, String> {
        let mut checks = checks.into_iter().peekable();
        if checks.peek().is_none() {
            return Ok(self);
        }
        match self.checks_mut() {
            Some(existing) => {
                existing.extend(checks);
                Ok(self)
            }
            None => Err(
                "a named type cannot take checks where it is used; put the checks on the type"
                    .into(),
            ),
        }
    }

    /// What rsfx recorded of a decoding step Effect runs in JavaScript (see [`Decoding`]): the
    /// default if the node has one, else its `catchDecoding`.
    pub fn decoding(&self) -> Option<Decoding<'_>> {
        self.decoding_default()
            .map(Decoding::Default)
            .or_else(|| self.decoding_fallback())
    }

    /// The `withDecodingDefault` value recorded on this node.
    pub fn decoding_default(&self) -> Option<&Value> {
        self.recorded(DECODING_DEFAULT)
    }

    /// The `catchDecoding` recorded on this node, which may sit with a default it catches.
    pub fn decoding_fallback(&self) -> Option<Decoding<'_>> {
        let caught = self.recorded(CATCH_DECODING)?;
        Some(match caught.get("value") {
            Some(value) => Decoding::Fallback(value),
            None => Decoding::Absent,
        })
    }

    fn recorded(&self, key: &str) -> Option<&Value> {
        // Effect's `annotate` puts a checked node's annotations on its last check.
        let on_check = || match self.checks().last()? {
            Check::Filter { annotations, .. } | Check::FilterGroup { annotations, .. } => {
                annotations.as_ref()?.get(key)
            }
        };
        self.annotations()
            .and_then(|annotations| annotations.get(key))
            .or_else(on_check)
    }

    /// The schema under this node's fallback or default. rsfx's export holds it in a union of
    /// one, so a named schema stays one type; any other node is its own.
    pub fn held(&self) -> &Representation {
        match self {
            Self::Union { types, checks, .. }
                if types.len() == 1 && checks.is_empty() && self.decoding().is_some() =>
            {
                &types[0]
            }
            _ => self,
        }
    }

    /// This node without what [`Representation::decoding`] reads.
    pub fn without_decoding(&self) -> Representation {
        let mut node = self.clone();
        let strip = |annotations: &mut Option<Annotations>| {
            if let Some(map) = annotations {
                map.remove(CATCH_DECODING);
                map.remove(DECODING_DEFAULT);
                if map.is_empty() {
                    *annotations = None;
                }
            }
        };
        if let Some(annotations) = node.annotations_mut() {
            strip(annotations);
        }
        if let Some(Check::Filter { annotations, .. } | Check::FilterGroup { annotations, .. }) =
            node.checks_mut().and_then(|checks| checks.last_mut())
        {
            strip(annotations);
        }
        node
    }

    /// Sets one annotation on this node (no-op on a `Reference`).
    pub fn annotate(mut self, key: &str, value: impl Into<Value>) -> Self {
        if let Some(annotations) = self.annotations_mut() {
            annotations
                .get_or_insert_with(Map::new)
                .insert(key.into(), value.into());
        }
        self
    }
}

impl PropertySignature {
    pub fn new(name: impl Into<String>, ty: Representation, is_optional: bool) -> Self {
        Self {
            name: PropertyKey::String(name.into()),
            ty,
            is_optional,
            is_mutable: false,
            annotations: None,
        }
    }
}

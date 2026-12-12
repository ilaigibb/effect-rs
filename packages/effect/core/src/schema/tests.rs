use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    self as schema, BigInt, BoolLiteral, DateTimeUtc, IntLiteral, Schema, StringInt, TaggedOption,
    Uint8Array,
};

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct User {
    #[schema(check(is_min_length(1)))]
    display_name: String,
    #[schema(safe_int)]
    age: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nickname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    team: Option<String>,
    manager: Option<String>,
}

#[test]
fn error_paths_are_written_as_effect_writes_them() {
    let error =
        schema::decode::<Vec<User>>(json!([{ "displayName": "Ada", "age": 36 }])).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Missing key
  at [0][\"manager\"]"
    );
}

#[test]
fn struct_rules_follow_effect_not_serde() {
    let valid = json!({ "displayName": "Ada", "age": 36, "manager": null });
    let user: User = schema::decode(valid.clone()).unwrap();
    assert_eq!(schema::encode(&user).unwrap(), valid);

    // Serde would accept every one of these; Effect rejects them.
    let rejected = [
        json!({ "displayName": "", "age": 36, "manager": null }),
        json!({ "displayName": "Ada", "age": 36 }),
        json!({ "displayName": "Ada", "age": 36.5, "manager": null }),
        json!({ "displayName": "Ada", "age": 9_007_199_254_740_992_u64, "manager": null }),
        json!({ "displayName": "Ada", "age": 36, "manager": null, "team": null }),
    ];
    for value in rejected {
        assert!(schema::decode::<User>(value.clone()).is_err(), "{value}");
    }
    // `Schema.optional` takes `null` as `undefined`; extra keys are ignored like Effect does.
    let lenient =
        json!({ "displayName": "Ada", "age": 1, "manager": "Bo", "nickname": null, "extra": 1 });
    assert_eq!(schema::decode::<User>(lenient).unwrap().nickname, None);
}

#[test]
fn encode_refuses_what_effect_would_reject() {
    let user = User {
        display_name: String::new(),
        age: 1,
        nickname: None,
        team: None,
        manager: None,
    };
    assert!(schema::encode(&user).is_err());
    assert!(schema::encode(&f64::NAN).is_err());
}

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "_tag")]
enum Shape {
    Circle { radius: f64 },
    Square { side: f64 },
    Empty,
}

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    ReadOnly,
    ReadWrite,
}

#[test]
fn enums_describe_their_serde_representation() {
    let shape = Shape::Circle { radius: 1.5 };
    let json = schema::encode(&shape).unwrap();
    assert_eq!(json, json!({ "_tag": "Circle", "radius": 1.5 }));
    assert_eq!(schema::decode::<Shape>(json).unwrap(), shape);
    assert!(schema::decode::<Shape>(json!({ "_tag": "Circle" })).is_err());
    assert_eq!(
        schema::decode::<Mode>(json!("read-only")).unwrap(),
        Mode::ReadOnly
    );
    assert!(schema::decode::<Mode>(json!("ReadOnly")).is_err());
}

#[derive(Schema, Serialize, Deserialize)]
struct Tree {
    value: f64,
    children: Vec<Tree>,
}

#[test]
fn recursion_is_a_suspended_reference() {
    let document = schema::document::<Tree>();
    assert_eq!(
        document.representation,
        schema::Representation::reference("Tree")
    );
    let tree = serde_json::to_value(&document.references["Tree"]).unwrap();
    assert_eq!(
        tree["propertySignatures"][1]["type"]["rest"][0],
        json!({ "_tag": "Suspend", "checks": [], "thunk": { "_tag": "Reference", "$ref": "Tree" } })
    );
    let nested = json!({ "value": 1, "children": [{ "value": 2, "children": [{ "value": "x", "children": [] }] }] });
    assert!(schema::decode::<Tree>(nested).is_err());
}

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(transparent)]
#[schema(check(is_pattern("^[a-z]+$")))]
struct Slug(String);

#[test]
fn newtypes_are_named_and_carry_their_checks() {
    assert_eq!(
        schema::document::<Slug>().representation,
        schema::Representation::reference("Slug")
    );
    assert!(schema::decode::<Slug>(json!("abc")).is_ok());
    assert!(schema::decode::<Slug>(json!("ABC")).is_err());
}

#[test]
fn ready_made_types_use_effect_json_forms() {
    let bytes = Uint8Array(vec![1, 2, 255]);
    assert_eq!(schema::encode(&bytes).unwrap(), json!("AQL/"));
    let date: DateTimeUtc = schema::decode(json!("2020-01-01T00:00:00+02:00")).unwrap();
    // Its own serde writes Effect's spelling, so values that never pass through `encode` (an RPC
    // result, a payload) do too. chrono's would write `22:00:00Z`.
    assert_eq!(
        serde_json::to_value(date).unwrap(),
        json!("2019-12-31T22:00:00.000Z")
    );
    assert_eq!(
        schema::encode(&date).unwrap(),
        json!("2019-12-31T22:00:00.000Z")
    );
    // Effect's dates hold milliseconds, so finer digits are dropped on the way in and out.
    let fine: DateTimeUtc = schema::decode(json!("2020-01-01T00:00:00.123456Z")).unwrap();
    assert_eq!(fine.timestamp_subsec_nanos(), 123_000_000);
    let finer = DateTimeUtc::from(chrono::DateTime::from_timestamp(0, 123_456_789).unwrap());
    assert_eq!(
        serde_json::to_value(finer).unwrap(),
        json!("1970-01-01T00:00:00.123Z")
    );
    // chrono spells these years `-0001` and `+10000`, which `Date` cannot read.
    for (millis, effect) in [
        (-62_198_755_200_000, "-000001-01-01T00:00:00.000Z"),
        (253_402_300_800_000, "+010000-01-01T00:00:00.000Z"),
    ] {
        let date = DateTimeUtc::from_timestamp_millis(millis).unwrap();
        assert_eq!(serde_json::to_value(date).unwrap(), json!(effect));
        assert_eq!(
            serde_json::from_value::<DateTimeUtc>(json!(effect)).unwrap(),
            date
        );
    }
    let id: schema::Uuid = schema::decode(json!("0F8FAD5B-D9CB-469F-A165-70867728950E")).unwrap();
    assert_eq!(
        schema::encode(&id).unwrap(),
        json!("0f8fad5b-d9cb-469f-a165-70867728950e")
    );
    // Effect's UUID: hyphenated, a version, and the RFC variant.
    assert!(schema::decode::<schema::Uuid>(json!("0f8fad5bd9cb469fa16570867728950e")).is_err());
    assert!(schema::encode(&schema::Uuid::from_u128(1)).is_err());
    let big: BigInt = schema::decode(json!("-007")).unwrap();
    assert_eq!(schema::encode(&big).unwrap(), json!("-7"));
    let wide = StringInt(u64::MAX);
    assert_eq!(
        schema::encode(&wide).unwrap(),
        json!("18446744073709551615")
    );
    assert!(schema::decode::<StringInt<u64>>(json!("-1")).is_err());
    let some: TaggedOption<u8> = schema::decode(json!({ "_tag": "Some", "value": 3 })).unwrap();
    assert_eq!(some, TaggedOption::Some(3));
    assert!(schema::decode::<TaggedOption<u8>>(json!({ "_tag": "Some", "value": 300 })).is_err());
}

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(untagged)]
enum Versioned {
    V1 {
        version: IntLiteral<1>,
        ok: BoolLiteral<true>,
    },
    V2 {
        version: IntLiteral<2>,
    },
}

#[test]
fn number_and_boolean_literals_pick_union_members() {
    let v1: Versioned = schema::decode(json!({ "version": 1.0, "ok": true })).unwrap();
    assert_eq!(
        v1,
        Versioned::V1 {
            version: IntLiteral,
            ok: BoolLiteral
        }
    );
    assert_eq!(
        schema::encode(&v1).unwrap(),
        json!({ "version": 1, "ok": true })
    );
    assert!(matches!(
        schema::decode(json!({ "version": 2 })).unwrap(),
        Versioned::V2 { .. }
    ));
    assert!(schema::decode::<Versioned>(json!({ "version": 1, "ok": false })).is_err());
    assert!(schema::decode::<Versioned>(json!({ "version": 3 })).is_err());
}

#[derive(Schema, Serialize, Deserialize, Debug)]
struct Reading {
    #[serde(with = "rsfx::schema::number")]
    value: f64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "rsfx::schema::number"
    )]
    previous: Option<f64>,
    #[serde(with = "rsfx::schema::number")]
    history: Vec<f64>,
}

#[test]
fn non_finite_numbers_cross_as_effect_strings() {
    let wire = json!({ "value": "NaN", "previous": "-Infinity", "history": [1.5, "Infinity"] });
    let reading: Reading = schema::decode(wire.clone()).unwrap();
    assert!(reading.value.is_nan());
    assert_eq!(reading.previous, Some(f64::NEG_INFINITY));
    assert_eq!(schema::encode(&reading).unwrap(), wire);
    // Without the module serde writes `null`, which Effect would reject.
    assert!(schema::encode(&f64::NAN).is_err());
}

#[test]
fn unsupported_checks_fail_when_the_parser_is_built() {
    let document = schema::Document {
        representation: schema::Representation::string()
            .with_checks([schema::Check::filter("my/custom", serde_json::Value::Null)])
            .unwrap(),
        references: Default::default(),
    };
    assert!(matches!(
        schema::Parser::new(document),
        Err(schema::SchemaError::Unsupported(_))
    ));
}

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
struct Checked {
    #[schema(check(is_min_length(1)))]
    name: String,
    #[schema(check(is_between(0.5, 1e21)))]
    ratio: f64,
    #[schema(check(is_starting_with("a\"b")))]
    prefixed: String,
    #[schema(check(is_pattern("^a+$")))]
    pattern: String,
    #[schema(check(is_multiple_of(0.25)))]
    step: f64,
}

#[test]
fn failed_checks_read_as_effect_reads_them() {
    let valid =
        json!({ "name": "a", "ratio": 1, "prefixed": "a\"b", "pattern": "aa", "step": 0.5 });
    let cases = [
        ("name", json!(""), "a value with a length of at least 1"),
        ("ratio", json!(2e21), "a value between 0.5 and 1e+21"),
        ("prefixed", json!("x"), "a string starting with \"a\\\"b\""),
        ("pattern", json!("b"), "a string matching the RegExp ^a+$"),
        ("step", json!(1.1), "a value that is a multiple of 0.25"),
    ];
    for (key, value, expected) in cases {
        let mut input = valid.clone();
        input[key] = value;
        let error = schema::decode::<Checked>(input).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("Expected {expected}\n  at [\"{key}\"]")
        );
    }
}

#[test]
fn javascript_values_decode_as_the_schema_itself_decodes_them() {
    let message = |error: schema::SchemaError| error.to_string();
    // Expected texts from Effect 4.2.0's `Schema.decodeUnknown(schema)`.
    assert_eq!(
        message(schema::decode_js::<f64>(json!("yes")).unwrap_err()),
        "Expected number"
    );
    assert_eq!(
        message(schema::decode_js::<BigInt>(json!("1")).unwrap_err()),
        "Expected bigint"
    );
    assert_eq!(
        message(schema::decode_js::<DateTimeUtc>(json!("2020-01-01T00:00:00Z")).unwrap_err()),
        "Expected DateTime.Utc"
    );
    assert_eq!(
        message(schema::decode_js::<Option<String>>(json!(1)).unwrap_err()),
        "Expected string | null"
    );
    // What JSON can't hold comes as its JSON codec's string.
    let reading: Reading =
        schema::decode_js(json!({ "value": "Infinity", "history": [] })).unwrap();
    assert_eq!(reading.value, f64::INFINITY);
    assert_eq!(
        schema::decode_js::<Uint8Array>(json!("AQI=")).unwrap(),
        Uint8Array(vec![1, 2])
    );
}

#[test]
fn an_export_marks_a_named_type_with_its_path_and_a_built_in_with_none() {
    let json = schema::Export::new()
        .schema::<User>("User")
        .schema::<bool>("Flag")
        .to_json();
    let user = json["representations"][0]["$ref"].as_str().unwrap();
    let path = json["references"][user]["annotations"]["rsfx/rust"]
        .as_str()
        .unwrap();
    assert!(path.ends_with("::User"), "{path}");
    assert_eq!(json["representations"][1].get("annotations"), None);
}

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(transparent)]
#[schema(check(is_min_length(1)))]
struct Inner(String);

#[derive(Schema, Serialize, Deserialize, Debug, PartialEq)]
#[serde(transparent)]
struct Outer(Inner);

#[test]
fn a_newtype_around_a_named_type_keeps_its_own_name_and_mark() {
    let json = schema::Export::new()
        .schema::<Inner>("Inner")
        .schema::<Outer>("Outer")
        .to_json();
    let outer = &json["references"][json["representations"][1]["$ref"].as_str().unwrap()];
    assert_eq!(outer["_tag"], "String");
    assert_eq!(outer["annotations"]["identifier"], "Outer");
    let path = outer["annotations"]["rsfx/rust"].as_str().unwrap();
    assert!(path.ends_with("::Outer"), "{path}");
    assert_eq!(outer["checks"].as_array().map(Vec::len), Some(1));
    assert!(schema::decode::<Outer>(json!("")).is_err());
    assert_eq!(
        schema::decode::<Outer>(json!("a")),
        Ok(Outer(Inner("a".into())))
    );
}

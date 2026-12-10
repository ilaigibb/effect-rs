//! Exit encodings as real effect@4.2.0 produced them with
//! `Schema.toCodecJson(Schema.Exit(Schema.String, Schema.Number, Schema.Defect()))`.
//! The RPC conformance suite checks the same shapes live against a running Effect server.

// Users name this crate `rsfx` through the facade, and derive output does too.
extern crate rsfx_core as rsfx;

use rsfx::{Cause, Defect, Exit};
use serde_json::json;

// i64 stands in for Schema.Number so the float formatting question stays out of these tests;
// `rsfx::rpc` writes numbers the way JavaScript does.
type TestExit = Exit<String, i64>;

fn encode(exit: &TestExit) -> String {
    serde_json::to_string(exit).unwrap()
}

#[test]
fn interrupt_always_carries_a_fiber_id() {
    assert_eq!(
        encode(&Exit::interrupt(None)),
        r#"{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}"#
    );
    assert_eq!(
        encode(&Exit::interrupt(Some(5))),
        r#"{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":5}]}"#
    );
}

#[test]
fn causes_keep_every_reason_in_order() {
    let exit = Exit::Failure {
        cause: Cause::fail(1).combine(Cause::die(Defect::error("TypeError", "x"))),
    };
    let wire = r#"{"_tag":"Failure","cause":[{"_tag":"Fail","error":1},{"_tag":"Die","defect":{"name":"TypeError","message":"x"}}]}"#;
    assert_eq!(encode(&exit), wire);
    assert_eq!(serde_json::from_str::<TestExit>(wire).unwrap(), exit);
}

#[test]
fn defects_are_any_json() {
    for (defect, wire) in [
        (Defect::message("boom"), json!("boom")),
        (Defect(json!(null)), json!(null)),
        (Defect(json!(42)), json!(42)),
        (
            Defect::error("Error", "secret crash detail"),
            json!({"name":"Error","message":"secret crash detail"}),
        ),
    ] {
        assert_eq!(
            serde_json::to_value(TestExit::die(defect)).unwrap(),
            json!({
                "_tag": "Failure",
                "cause": [{ "_tag": "Die", "defect": wire }]
            })
        );
    }
}

#[test]
fn success_and_void() {
    assert_eq!(
        encode(&Exit::succeed("hi".into())),
        r#"{"_tag":"Success","value":"hi"}"#
    );
    let void: Exit<(), ()> = Exit::succeed(());
    assert_eq!(
        serde_json::to_string(&void).unwrap(),
        r#"{"_tag":"Success","value":null}"#
    );
}

#[test]
fn redacted_crosses_as_its_value() {
    let secret = rsfx::Redacted::new("s".to_string());
    assert_eq!(serde_json::to_string(&secret).unwrap(), r#""s""#);
    assert_eq!(format!("{secret:?} {secret}"), "<redacted> <redacted>");
}

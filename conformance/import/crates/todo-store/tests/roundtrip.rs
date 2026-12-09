//! Every contract this workspace imports survives Rust to Effect and back.

#[test]
fn contracts_round_trip() {
    rsfx::testing::roundtrip();
}

/// `rsfx::arbitrary` reaches every member of a union and both sides of an optional key, as
/// Effect's `Arbitrary` does.
#[test]
fn arbitrary_values_cover_the_contract() {
    rsfx::import!({ Todo, TodoEvent } from "@acme/contracts");
    let events = rsfx::arbitrary::sample::<TodoEvent>(1, 50);
    for variant in ["created", "completed", "deleted"] {
        let made = |event: &TodoEvent| rsfx::schema::encode(event).unwrap()["type"] == variant;
        assert!(events.iter().any(made), "no `{variant}` event");
    }
    let todos = rsfx::arbitrary::sample::<Todo>(1, 50);
    assert!(todos.iter().any(|todo| todo.notes.is_some()));
    assert!(todos.iter().any(|todo| todo.notes.is_none()));
    assert!(todos.iter().any(|todo| todo.assignee.is_some()));
    assert!(todos.iter().any(|todo| todo.assignee.is_none()));
}

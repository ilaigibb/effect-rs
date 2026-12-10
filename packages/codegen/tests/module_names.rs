//! `import!` names an RPC group's module with its own copy of the generator's `module_name`. The
//! package leaves this test out, since it reaches into rsfx-macros' source.

#[path = "../../effect/macros/src/module_name.rs"]
mod macro_names;

use rsfx_build::emit::{KEYWORDS, module_name};

#[test]
fn import_names_group_modules_as_the_generator_does() {
    assert_eq!(macro_names::KEYWORDS, KEYWORDS);
    // Every name of up to four characters over letters of both cases, a digit and separators.
    let alphabet = ['a', 'B', 'c', 'D', '2', '_', '-', 'é'];
    let mut names = vec![String::new()];
    for length in 1..=4 {
        let shorter: Vec<String> = names
            .iter()
            .filter(|n| n.chars().count() == length - 1)
            .cloned()
            .collect();
        names.extend(
            shorter
                .iter()
                .flat_map(|name| alphabet.map(|c| format!("{name}{c}"))),
        );
    }
    let keywords = KEYWORDS.iter().flat_map(|keyword| {
        let mut chars = keyword.chars();
        let capitalized = chars
            .next()
            .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str());
        [keyword.to_string(), capitalized.unwrap_or_default()]
    });
    for name in names.into_iter().chain(keywords) {
        assert_eq!(
            macro_names::module_name(&name),
            module_name(&name),
            "{name:?}"
        );
    }
}

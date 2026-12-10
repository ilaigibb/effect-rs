//! JavaScript `RegExp` for `isPattern` and template literals, through `regress`, an ECMAScript
//! regex engine. Text is matched as UTF-16, as JavaScript sees it.

/// A compiled `new RegExp(source, flags)`.
#[derive(Debug)]
pub struct JsRegex {
    regex: regress::Regex,
    unicode: bool,
    sticky: bool,
}

pub fn compile(source: &str, flags: &str) -> Result<JsRegex, String> {
    let regex = regress::Regex::with_flags(source, flags).map_err(|error| {
        format!("pattern /{source}/{flags} is not a JavaScript regex rsfx can run: {error}")
    })?;
    let unicode = flags.contains('u') || flags.contains('v');
    Ok(JsRegex {
        regex,
        unicode,
        sticky: flags.contains('y'),
    })
}

impl JsRegex {
    /// `regExp.test(text)` with `lastIndex` at 0, as Effect's `isPattern` calls it.
    pub fn test(&self, text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().collect();
        // Without `u`, JavaScript sees code units, not code points. The leftmost match starts at 0
        // whenever any match does, so this is sticky matching too.
        let found = match self.unicode {
            true => self.regex.find_from_utf16(&units, 0).next(),
            false => self.regex.find_from_ucs2(&units, 0).next(),
        };
        found.is_some_and(|found| !self.sticky || found.start() == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::compile;

    #[test]
    fn javascript_semantics() {
        let trimmed = compile(r"^\S[\s\S]*\S$|^\S$|^$", "").unwrap();
        assert!(!trimmed.test("a\u{FEFF}"));
        assert!(trimmed.test("a\u{0085}"));
        assert!(!compile("^.$", "").unwrap().test("\r"));
        assert!(compile("^.$", "s").unwrap().test("\r"));
        assert!(
            compile(r"^(?=.*\d)(?<!x)\p{L}+\d$", "u")
                .unwrap()
                .test("ab1")
        );
        // Without `u`, an astral character is two code units.
        assert!(compile("^..$", "").unwrap().test("😀"));
        assert!(compile("^.$", "u").unwrap().test("😀"));
        assert!(!compile("b", "y").unwrap().test("ab"));
        assert!(compile("(", "").is_err());
    }
}

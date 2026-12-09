//! `#[rpc(...)]`: writes the `rsfx_rpc::Rpc` impl for a payload type. Parsed by hand, without
//! `syn`, because this is all it needs and macros are the slowest thing we compile.

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};

pub fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    match try_expand(attr, item.clone()) {
        Ok(tokens) => tokens,
        Err((message, span)) => {
            let mut out = item;
            out.extend(compile_error(&message, span));
            out
        }
    }
}

type Error = (String, Span);

fn try_expand(attr: TokenStream, item: TokenStream) -> Result<TokenStream, Error> {
    let name = item_name(&item)?;
    let mut tag = None;
    let mut success = None;
    let mut error = None;
    let mut stream = false;
    for argument in split_commas(attr) {
        let mut tokens = argument.into_iter();
        let Some(TokenTree::Ident(key)) = tokens.next() else {
            return Err((
                "expected `tag = \"..\"`, `success = Type`, `error = Type` or `stream`".into(),
                Span::call_site(),
            ));
        };
        let rest: Vec<TokenTree> = tokens.collect();
        let value = match rest.split_first() {
            None => None,
            Some((TokenTree::Punct(eq), value)) if eq.as_char() == '=' && !value.is_empty() => {
                Some(value.iter().cloned().collect::<TokenStream>())
            }
            _ => return Err((format!("expected `{key} = ...`"), key.span())),
        };
        match (key.to_string().as_str(), value) {
            ("stream", None) => stream = true,
            ("tag", Some(value)) => tag = Some(value),
            ("success", Some(value)) => success = Some(value),
            ("error", Some(value)) => error = Some(value),
            (other, _) => {
                return Err((
                    format!(
                        "unknown `rpc` option `{other}`; expected `tag`, `success`, `error` or `stream`"
                    ),
                    key.span(),
                ));
            }
        }
    }
    let tag = tag.unwrap_or_else(|| TokenTree::Literal(Literal::string(&name.to_string())).into());
    let success = success.unwrap_or_else(|| "()".parse().unwrap());
    let krate = crate::crate_path("rsfx_rpc", "rpc");
    let error = error.unwrap_or_else(|| format!("{krate}::Never").parse().unwrap());
    let kind = match stream {
        true => format!("{krate}::Streaming"),
        false => format!("{krate}::Unary"),
    };

    let body: TokenStream = format!(
        "const TAG: &'static str = {tag}; type Kind = {kind}; type Success = {success}; type Error = {error};"
    )
    .parse()
    .map_err(|_| ("could not parse the `rpc` options".to_owned(), Span::call_site()))?;
    let mut out = item;
    out.extend(
        format!("impl {krate}::Rpc for {name}")
            .parse::<TokenStream>()
            .unwrap(),
    );
    out.extend([TokenTree::Group(Group::new(Delimiter::Brace, body))]);
    Ok(out)
}

/// The name of the `struct` or `enum` the attribute is on.
fn item_name(item: &TokenStream) -> Result<Ident, Error> {
    let mut tokens = item.clone().into_iter();
    while let Some(token) = tokens.next() {
        if let TokenTree::Ident(keyword) = &token
            && matches!(keyword.to_string().as_str(), "struct" | "enum")
        {
            let Some(TokenTree::Ident(name)) = tokens.next() else {
                break;
            };
            if let Some(TokenTree::Punct(punct)) = tokens.next()
                && punct.as_char() == '<'
            {
                return Err(("`rpc` payload types cannot be generic".into(), name.span()));
            }
            return Ok(name);
        }
    }
    Err((
        "`rpc` goes on the payload `struct` or `enum`".into(),
        Span::call_site(),
    ))
}

/// Splits on commas outside `<...>`, so `success = Vec<(A, B)>` stays whole.
fn split_commas(tokens: TokenStream) -> Vec<TokenStream> {
    let mut parts = vec![TokenStream::new()];
    let mut depth = 0i32;
    for token in tokens {
        if let TokenTree::Punct(punct) = &token {
            match punct.as_char() {
                '<' => depth += 1,
                '>' if punct.spacing() == Spacing::Alone || depth > 0 => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(TokenStream::new());
                    continue;
                }
                _ => {}
            }
        }
        parts.last_mut().unwrap().extend([token]);
    }
    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

fn compile_error(message: &str, span: Span) -> TokenStream {
    let mut punct = Punct::new('!', Spacing::Alone);
    punct.set_span(span);
    let mut literal = Literal::string(message);
    literal.set_span(span);
    let mut group = Group::new(Delimiter::Parenthesis, TokenTree::Literal(literal).into());
    group.set_span(span);
    let mut path: TokenStream = "::core::compile_error".parse().unwrap();
    path.extend([TokenTree::Punct(punct), TokenTree::Group(group)]);
    path.extend(";".parse::<TokenStream>().unwrap());
    path
}

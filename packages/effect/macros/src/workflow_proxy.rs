//! `workflow_proxy!(order_rpcs::ProcessOrder)`: a macro only because the other two RPCs' names
//! are made from the first's, which `macro_rules!` cannot do.

use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::quote;

pub fn expand(input: TokenStream) -> TokenStream {
    let mut module: Vec<TokenTree> = input.into_iter().collect();
    let Some(TokenTree::Ident(execute)) = module.pop() else {
        return syn::Error::new(
            Span::call_site(),
            "expected the RPC that runs the workflow, such as `order_rpcs::ProcessOrder`",
        )
        .into_compile_error();
    };
    let module: TokenStream = module.into_iter().collect();
    let discard = Ident::new(&format!("{execute}Discard"), execute.span());
    let resume = Ident::new(&format!("{execute}Resume"), execute.span());
    quote! {
        ::rsfx::workflow::WorkflowProxy {
            execute: |#module #execute(payload)| payload,
            discard: |#module #discard(payload)| payload,
            resume: |#module #resume { execution_id }| execution_id,
        }
    }
}

//! Macros behind LocalRouter's control commands.
//!
//! A control command is an ordinary function in `lr-core` marked
//! `#[command]`. It is callable from Rust as written, and by name with JSON
//! arguments through the table [`command_table!`] builds. The desktop app and
//! the control API both dispatch through that table.

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{braced, parse_macro_input, FnArg, Ident, ItemFn, Pat, Path, ReturnType, Token, Type};

/// Name of the generated dispatcher for the command `name`.
fn dispatcher_ident(name: &Ident) -> Ident {
    format_ident!("__dispatch_{}", name)
}

/// `client_id` → `clientId`, the casing the frontend passes to `invoke`.
fn camel_case(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len());
    let mut upper = false;
    for c in ident.trim_start_matches('_').chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn last_segment(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(path) => path.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

/// Make a function callable by name with JSON arguments.
///
/// Parameters typed `State<'_, T>` and `AppHandle` are supplied by the core.
/// Every other parameter is read from the JSON arguments under its camelCase
/// name; a missing `Option` is `None`. A `Result` return reports `Err` to the
/// caller. Synchronous commands run on a blocking thread.
#[proc_macro_attribute]
pub fn command(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let function = parse_macro_input!(item as ItemFn);
    let name = &function.sig.ident;
    let command = name.to_string();
    let dispatcher = dispatcher_ident(name);

    let mut bindings = Vec::new();
    let mut arguments = Vec::new();
    for (index, input) in function.sig.inputs.iter().enumerate() {
        let FnArg::Typed(input) = input else {
            return syn::Error::new_spanned(input, "a command cannot take `self`")
                .to_compile_error()
                .into();
        };
        let ty = &input.ty;
        let binding = format_ident!("__arg{}", index);
        match last_segment(ty).as_deref() {
            Some("State") => bindings.push(quote! {
                let #binding = __app.command_state(#command)?;
            }),
            Some("AppHandle") => bindings.push(quote! {
                let #binding = __app.clone();
            }),
            _ => {
                let Pat::Ident(pattern) = &*input.pat else {
                    return syn::Error::new_spanned(&input.pat, "a command argument needs a name")
                        .to_compile_error()
                        .into();
                };
                let key = camel_case(&pattern.ident.to_string());
                bindings.push(quote! {
                    let #binding: #ty = __args.take(#command, #key)?;
                });
            }
        }
        arguments.push(quote!(#binding));
    }

    let returns_result = matches!(
        &function.sig.output,
        ReturnType::Type(_, ty) if last_segment(ty).as_deref() == Some("Result")
    );
    let respond = if returns_result {
        quote!(crate::dispatch::respond_result(__output))
    } else {
        quote!(crate::dispatch::respond_value(__output))
    };

    let body = if function.sig.asyncness.is_some() {
        quote! {
            ::std::boxed::Box::pin(async move {
                #(#bindings)*
                let __output = #name(#(#arguments),*).await;
                #respond
            })
        }
    } else {
        quote! {
            crate::dispatch::blocking(move || {
                #(#bindings)*
                let __output = #name(#(#arguments),*);
                #respond
            })
        }
    };

    quote! {
        #function

        #[doc(hidden)]
        #[allow(unused_mut, unused_variables, clippy::let_unit_value, clippy::unit_arg)]
        pub(crate) fn #dispatcher(
            __app: crate::host::AppHandle,
            mut __args: crate::dispatch::Args,
        ) -> crate::dispatch::CommandFuture {
            #body
        }
    }
    .into()
}

struct Group {
    grants: Vec<Ident>,
    commands: Punctuated<Path, Token![,]>,
}

struct Table {
    groups: Vec<Group>,
}

impl Parse for Table {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut groups = Vec::new();
        while !input.is_empty() {
            let mut grants = vec![input.parse()?];
            while input.peek(Token![+]) {
                input.parse::<Token![+]>()?;
                grants.push(input.parse()?);
            }
            let content;
            braced!(content in input);
            groups.push(Group {
                grants,
                commands: content.parse_terminated(Path::parse, Token![,])?,
            });
        }
        Ok(Self { groups })
    }
}

/// Build the slice of command specifications from commands grouped by the
/// grants a remote caller needs, all of them when joined by `+`:
///
/// ```ignore
/// command_table! {
///     Read { control::commands::get_server_status, }
///     Configuration + Secrets { control::commands::get_config, }
///     Manage { control::commands_engines::install_engine, }
/// }
/// ```
#[proc_macro]
pub fn command_table(input: TokenStream) -> TokenStream {
    let table = parse_macro_input!(input as Table);
    let mut entries = Vec::new();
    for group in &table.groups {
        let grants = &group.grants;
        for path in &group.commands {
            let mut dispatcher = path.clone();
            let Some(last) = dispatcher.segments.last_mut() else {
                continue;
            };
            let name = last.ident.to_string();
            last.ident = dispatcher_ident(&last.ident);
            entries.push(quote! {
                crate::dispatch::CommandSpec {
                    name: #name,
                    grants: &[#(crate::dispatch::Grant::#grants),*],
                    run: #dispatcher,
                }
            });
        }
    }
    quote!(&[#(#entries),*]).into()
}

#[cfg(test)]
mod tests {
    use super::camel_case;

    #[test]
    fn argument_names_match_the_frontend_casing() {
        assert_eq!(camel_case("client_id"), "clientId");
        assert_eq!(camel_case("id"), "id");
        assert_eq!(camel_case("_unused_arg"), "unusedArg");
        assert_eq!(camel_case("max_tokens_2"), "maxTokens2");
    }
}

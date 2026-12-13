//! Derive macro for `ferrum_ecs::Component` (ADR-0003).
//!
//! - `#[derive(Component)]` — auto-assigned runtime-only ID (trait const 0).
//! - `#[derive(Component)] #[component(id = N)]` — stable explicit ID,
//!   N must be in `256..=65535` (compile-time checked). Reserved engine IDs
//!   `1..=255` are assigned by manual trait impls in the engine itself.
//!
//! The expansion also submits an inventory registration entry (type name,
//! explicit ID, register function) used by `World::register_all_inventory`.
//! Generic component types are not supported on stage 1.

use proc_macro::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::{Attribute, DeriveInput, Meta, MetaNameValue, Token, parse_macro_input};

fn explicit_id(attrs: &[Attribute]) -> Result<Option<u64>, syn::Error> {
    let mut found = None;
    for attr in attrs {
        if !attr.path().is_ident("component") {
            continue;
        }
        let list = match &attr.meta {
            Meta::List(list) => list,
            _ => {
                return Err(syn::Error::new_spanned(
                    attr,
                    "expected #[component(id = N)]",
                ));
            }
        };
        let args =
            list.parse_args_with(Punctuated::<MetaNameValue, Token![,]>::parse_terminated)?;
        for arg in args {
            if !arg.path.is_ident("id") {
                return Err(syn::Error::new_spanned(
                    &arg.path,
                    "unknown component attribute; expected `id`",
                ));
            }
            let syn::Expr::Lit(expr_lit) = arg.value else {
                return Err(syn::Error::new_spanned(
                    &arg.value,
                    "component id must be an integer literal",
                ));
            };
            let syn::Lit::Int(lit) = expr_lit.lit else {
                return Err(syn::Error::new_spanned(
                    &expr_lit.lit,
                    "component id must be an integer literal",
                ));
            };
            let value: u64 = lit.base10_parse()?;
            if found.is_some() {
                return Err(syn::Error::new_spanned(
                    &lit,
                    "duplicate component id attribute",
                ));
            }
            found = Some(value);
        }
    }
    Ok(found)
}

#[proc_macro_derive(Component, attributes(component))]
pub fn derive_component(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let expanded = expand(&input).unwrap_or_else(|err| err.to_compile_error());
    expanded.into()
}

fn expand(input: &DeriveInput) -> Result<proc_macro2::TokenStream, syn::Error> {
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "ferrum Component derive does not support generic component types (stage 1)",
        ));
    }
    let ident = &input.ident;
    let id = explicit_id(&input.attrs)?;
    let (id_const_tokens, inventory_id_tokens) = match id {
        Some(n) => {
            // Диапазон проверяется в u64 ДО приведения: `n as u32` обрезал бы
            // 2^32+256 до 256, и assert пропустил бы недопустимый ID.
            if !(256..=65535).contains(&n) {
                return Err(syn::Error::new_spanned(
                    &input.ident,
                    "explicit component id must be in 256..=65535 (ADR-0003)",
                ));
            }
            let n = n as u32;
            (
                quote! {
                    const ID: u32 = {
                        assert!(
                            #n >= 256 && #n <= 65535,
                            "explicit component id must be in 256..=65535 (ADR-0003)"
                        );
                        #n
                    };
                },
                quote! { Some(#n) },
            )
        }
        None => (quote! { const ID: u32 = 0; }, quote! { None }),
    };
    Ok(quote! {
        impl ::ferrum_ecs::Component for #ident {
            #id_const_tokens
        }

        ::ferrum_ecs::inventory::submit! {
            ::ferrum_ecs::ComponentRegistration {
                name: (|| ::std::any::type_name::<#ident>()) as fn() -> &'static str,
                explicit_id: #inventory_id_tokens,
                register: (|world: &mut ::ferrum_ecs::World| {
                    world.register::<#ident>();
                }) as fn(&mut ::ferrum_ecs::World),
            }
        }
    })
}

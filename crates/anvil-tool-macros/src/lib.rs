use proc_macro::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{DeriveInput, Expr, ExprLit, Ident, Lit, MetaNameValue, Token, parse_macro_input};

struct ToolAttrArgs {
    name: String,
    label: String,
    kind: Ident,
    group: Ident,
    target: Ident,
    row: usize,
    col: usize,
    mutates_stack: bool,
    desc: String,
}

impl Parse for ToolAttrArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let pairs = Punctuated::<MetaNameValue, Token![,]>::parse_terminated(input)?;
        let mut name = None;
        let mut label = None;
        let mut kind = None;
        let mut group = None;
        let mut target = None;
        let mut row = None;
        let mut col = None;
        let mut mutates_stack = false;
        let mut desc = None;

        for nv in pairs {
            let key = nv
                .path
                .get_ident()
                .ok_or_else(|| syn::Error::new_spanned(&nv.path, "expected identifier key"))?
                .to_string();
            match key.as_str() {
                "name" => name = Some(parse_str_expr(&nv.value)?),
                "label" => label = Some(parse_str_expr(&nv.value)?),
                "kind" => kind = Some(parse_ident_or_str(&nv.value)?),
                "group" => group = Some(parse_ident_or_str(&nv.value)?),
                "target" => target = Some(parse_ident_or_str(&nv.value)?),
                "row" => row = Some(parse_usize_expr(&nv.value)?),
                "col" => col = Some(parse_usize_expr(&nv.value)?),
                "mutates_stack" => mutates_stack = parse_bool_expr(&nv.value)?,
                "desc" => desc = Some(parse_str_expr(&nv.value)?),
                other => {
                    return Err(syn::Error::new_spanned(
                        &nv.path,
                        format!("unknown #[tool(...)] attribute key `{other}`"),
                    ));
                }
            }
        }

        Ok(Self {
            name: name.ok_or_else(|| input.error("missing `name = \"...\"` in #[tool(...)]"))?,
            label: label
                .ok_or_else(|| input.error("missing `label = \"...\"` in #[tool(...)]"))?,
            kind: kind.unwrap_or_else(|| Ident::new("Tool", proc_macro2::Span::call_site())),
            group: group.ok_or_else(|| input.error("missing `group = ...` in #[tool(...)]"))?,
            target: target.ok_or_else(|| input.error("missing `target = ...` in #[tool(...)]"))?,
            row: row.ok_or_else(|| input.error("missing `row = <usize>` in #[tool(...)]"))?,
            col: col.ok_or_else(|| input.error("missing `col = <usize>` in #[tool(...)]"))?,
            mutates_stack,
            desc: desc.ok_or_else(|| input.error("missing `desc = \"...\"` in #[tool(...)]"))?,
        })
    }
}

fn parse_str_expr(expr: &Expr) -> syn::Result<String> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Str(s), ..
    }) = expr
    {
        Ok(s.value())
    } else {
        Err(syn::Error::new_spanned(expr, "expected string literal"))
    }
}

fn parse_usize_expr(expr: &Expr) -> syn::Result<usize> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Int(i), ..
    }) = expr
    {
        i.base10_parse::<usize>()
    } else {
        Err(syn::Error::new_spanned(expr, "expected integer literal"))
    }
}

fn parse_bool_expr(expr: &Expr) -> syn::Result<bool> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Bool(b), ..
    }) = expr
    {
        Ok(b.value())
    } else {
        Err(syn::Error::new_spanned(expr, "expected boolean literal"))
    }
}

fn parse_ident_or_str(expr: &Expr) -> syn::Result<Ident> {
    match expr {
        Expr::Path(p) => p
            .path
            .get_ident()
            .cloned()
            .ok_or_else(|| syn::Error::new_spanned(expr, "expected identifier")),
        Expr::Lit(ExprLit {
            lit: Lit::Str(s), ..
        }) => syn::parse_str::<Ident>(&s.value())
            .map_err(|e| syn::Error::new_spanned(expr, format!("invalid identifier: {e}"))),
        _ => Err(syn::Error::new_spanned(
            expr,
            "expected identifier or string identifier",
        )),
    }
}

/// Derive a complete compile-time tool catalog on a unit enum where every variant carries:
/// `#[tool(name = "...", label = "...", group = ..., target = ..., row = 0, col = 0, mutates_stack = true, desc = "...")]`.
///
/// Generates:
/// - `Self::ALL: &'static [Self]`
/// - `Self::CATALOG: &'static [crate::ToolDescriptor]`
/// - `self.name() -> &'static str`
/// - `self.label() -> &'static str`
/// - `self.group() -> crate::ToolGroup`
/// - `self.target() -> crate::ToolTarget`
/// - `self.row() -> usize`, `self.col() -> usize`
/// - `self.mutates_stack() -> bool`
/// - `self.description() -> &'static str`
/// - `self.descriptor() -> crate::ToolDescriptor`
/// - `Self::from_name(&str) -> Option<Self>`
#[proc_macro_derive(AnvilToolCatalog, attributes(tool))]
pub fn derive_anvil_tool_catalog(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let enum_ident = &input.ident;

    let syn::Data::Enum(data_enum) = &input.data else {
        return syn::Error::new_spanned(&input, "AnvilToolCatalog can only be derived on enums")
            .to_compile_error()
            .into();
    };

    let mut variants_idents = Vec::new();
    let mut name_arms = Vec::new();
    let mut label_arms = Vec::new();
    let mut kind_arms = Vec::new();
    let mut group_arms = Vec::new();
    let mut target_arms = Vec::new();
    let mut row_arms = Vec::new();
    let mut col_arms = Vec::new();
    let mut mutates_arms = Vec::new();
    let mut desc_arms = Vec::new();
    let mut from_name_arms = Vec::new();
    let mut catalog_entries = Vec::new();

    for variant in &data_enum.variants {
        if !matches!(variant.fields, syn::Fields::Unit) {
            return syn::Error::new_spanned(
                variant,
                "AnvilToolCatalog variants must be unit variants",
            )
            .to_compile_error()
            .into();
        }
        let Some(tool_attr) = variant.attrs.iter().find(|a| a.path().is_ident("tool")) else {
            return syn::Error::new_spanned(
                variant,
                "every AnvilToolCatalog variant requires a #[tool(...)] attribute",
            )
            .to_compile_error()
            .into();
        };
        let args = match tool_attr.parse_args::<ToolAttrArgs>() {
            Ok(a) => a,
            Err(err) => return err.to_compile_error().into(),
        };

        let v_ident = &variant.ident;
        let name = args.name;
        let label = args.label;
        let kind = args.kind;
        let group = args.group;
        let target = args.target;
        let row = args.row;
        let col = args.col;
        let mutates_stack = args.mutates_stack;
        let desc = args.desc;

        variants_idents.push(quote! { Self::#v_ident });
        name_arms.push(quote! { Self::#v_ident => #name });
        label_arms.push(quote! { Self::#v_ident => #label });
        kind_arms.push(quote! { Self::#v_ident => crate::CapabilityKind::#kind });
        group_arms.push(quote! { Self::#v_ident => crate::ToolGroup::#group });
        target_arms.push(quote! { Self::#v_ident => crate::ToolTarget::#target });
        row_arms.push(quote! { Self::#v_ident => #row });
        col_arms.push(quote! { Self::#v_ident => #col });
        mutates_arms.push(quote! { Self::#v_ident => #mutates_stack });
        desc_arms.push(quote! { Self::#v_ident => #desc });
        from_name_arms.push(quote! { #name => Some(Self::#v_ident) });
        catalog_entries.push(quote! {
            crate::ToolDescriptor {
                name: #name,
                label: #label,
                kind: crate::CapabilityKind::#kind,
                group: crate::ToolGroup::#group,
                target: crate::ToolTarget::#target,
                row: #row,
                col: #col,
                mutates_stack: #mutates_stack,
                description: #desc,
            }
        });
    }

    let expanded = quote! {
        impl #enum_ident {
            /// Ordered slice of every capability/tool variant declared on this catalog.
            pub const ALL: &'static [Self] = &[ #(#variants_idents),* ];

            /// Compile-time descriptor table driving both runtime registration and isometric visualizers.
            pub const CATALOG: &'static [crate::ToolDescriptor] = &[ #(#catalog_entries),* ];

            pub const fn name(self) -> &'static str {
                match self {
                    #(#name_arms),*
                }
            }

            pub const fn label(self) -> &'static str {
                match self {
                    #(#label_arms),*
                }
            }

            pub const fn kind(self) -> crate::CapabilityKind {
                match self {
                    #(#kind_arms),*
                }
            }

            pub const fn group(self) -> crate::ToolGroup {
                match self {
                    #(#group_arms),*
                }
            }

            pub const fn target(self) -> crate::ToolTarget {
                match self {
                    #(#target_arms),*
                }
            }

            pub const fn row(self) -> usize {
                match self {
                    #(#row_arms),*
                }
            }

            pub const fn col(self) -> usize {
                match self {
                    #(#col_arms),*
                }
            }

            pub const fn mutates_stack(self) -> bool {
                match self {
                    #(#mutates_arms),*
                }
            }

            pub const fn description(self) -> &'static str {
                match self {
                    #(#desc_arms),*
                }
            }

            pub const fn descriptor(self) -> crate::ToolDescriptor {
                crate::ToolDescriptor {
                    name: self.name(),
                    label: self.label(),
                    kind: self.kind(),
                    group: self.group(),
                    target: self.target(),
                    row: self.row(),
                    col: self.col(),
                    mutates_stack: self.mutates_stack(),
                    description: self.description(),
                }
            }

            pub fn from_name(raw: &str) -> Option<Self> {
                match raw {
                    #(#from_name_arms,)*
                    _ => None,
                }
            }
        }
    };

    TokenStream::from(expanded)
}

//! Procedural macros for telepatch (`sh!`, `cmd!`, `#[role]`, `#[playbook]`).
//! Re-exported by the `telepatch` crate; depend on that instead of this one.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{
    Block, Expr, ExprLit, FnArg, Ident, ItemFn, Lit, LitStr, Pat, PathArguments, PathSegment,
    ReturnType, Signature, Stmt, Token, Type,
};

/// Expands to the string `"telepatch-macros"`. Used by smoke tests to prove the re-export path.
#[doc(hidden)]
#[proc_macro]
pub fn __macros_marker(_input: TokenStream) -> TokenStream {
    quote!("telepatch-macros").into()
}

struct ShInput {
    host: Expr,
    cmd: LitStr,
    unless: Option<LitStr>,
    creates: Option<LitStr>,
    changed_if: Option<LitStr>,
}

fn string_lit(e: Expr, what: &str) -> syn::Result<LitStr> {
    match e {
        Expr::Lit(ExprLit {
            lit: Lit::Str(s), ..
        }) => Ok(s),
        other => Err(syn::Error::new_spanned(
            other,
            format!("{what} must be a string literal"),
        )),
    }
}

impl Parse for ShInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let host: Expr = input.parse()?;
        input.parse::<Token![,]>()?;
        let cmd = string_lit(input.parse()?, "the sh! command (format string)")?;
        let mut out = ShInput {
            host,
            cmd,
            unless: None,
            creates: None,
            changed_if: None,
        };
        while input.parse::<Option<Token![,]>>()?.is_some() {
            if input.is_empty() {
                break;
            }
            let name: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let value = string_lit(input.parse()?, &format!("`{name}`"))?;
            let slot = match name.to_string().as_str() {
                "unless" => &mut out.unless,
                "creates" => &mut out.creates,
                "changed_if" => &mut out.changed_if,
                _ => {
                    return Err(syn::Error::new(
                        name.span(),
                        format!(
                            "unknown sh! argument `{name}`; expected `unless`, `creates` or `changed_if`"
                        ),
                    ));
                }
            };
            if slot.is_some() {
                return Err(syn::Error::new(
                    name.span(),
                    format!("`{name}` given twice"),
                ));
            }
            *slot = Some(value);
        }
        Ok(out)
    }
}

/// Turn a literal with `{ident}` placeholders into a `format!` call whose
/// arguments are the shell-quoted `Display` output of each identifier.
/// `{{` and `}}` are literal braces.
fn interpolate(lit: &LitStr) -> syn::Result<TokenStream2> {
    let src = lit.value();
    let mut fmt = String::new();
    let mut args: Vec<TokenStream2> = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                fmt.push_str("{{");
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                fmt.push_str("}}");
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => {
                            return Err(syn::Error::new(
                                lit.span(),
                                "unclosed `{` in sh! string (write `{{` for a literal brace)",
                            ));
                        }
                    }
                }
                let ident = syn::parse_str::<Ident>(&name).map_err(|_| {
                    syn::Error::new(
                        lit.span(),
                        format!(
                            "unsupported placeholder `{{{name}}}`: only `{{identifier}}` is allowed (write `{{{{` for a literal brace)"
                        ),
                    )
                })?;
                let ident = Ident::new(&ident.to_string(), lit.span());
                fmt.push_str("{}");
                args.push(quote! {
                    ::telepatch::sh::quote(&::std::string::ToString::to_string(&#ident))
                });
            }
            '}' => {
                return Err(syn::Error::new(
                    lit.span(),
                    "unmatched `}` in sh! string (write `}}` for a literal brace)",
                ));
            }
            c => fmt.push(c),
        }
    }
    Ok(quote! { ::std::format!(#fmt #(, #args)*) })
}

fn opt(l: &Option<LitStr>) -> syn::Result<TokenStream2> {
    Ok(match l {
        Some(l) => {
            let e = interpolate(l)?;
            quote! { ::std::option::Option::Some(#e) }
        }
        None => quote! { ::std::option::Option::None },
    })
}

struct CmdInput {
    fmt: LitStr,
    args: Vec<Expr>,
}

impl Parse for CmdInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let fmt = string_lit(input.parse()?, "the cmd! command")?;
        let mut args = Vec::new();
        while input.parse::<Option<Token![,]>>()?.is_some() {
            if input.is_empty() {
                break;
            }
            args.push(input.parse()?);
        }
        Ok(CmdInput { fmt, args })
    }
}

/// `cmd!("cmd {var}")` or `cmd!("cmd {}", expr)`.
///
/// Expands to a `Script`, not an op. `{var}` quotes an in-scope identifier
/// the way `sh!` does; `{}` quotes the next argument; `{{` and `}}` are
/// literal braces.
#[proc_macro]
pub fn cmd(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as CmdInput);
    expand_cmd(&input.fmt, &input.args)
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

fn expand_cmd(fmt: &LitStr, args: &[Expr]) -> syn::Result<TokenStream2> {
    let src = fmt.value();
    let mut parts: Vec<TokenStream2> = Vec::new();
    let mut literal = String::new();
    let mut arg_i = 0usize;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                literal.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                literal.push('}');
            }
            '{' => {
                if !literal.is_empty() {
                    let s = std::mem::take(&mut literal);
                    parts.push(quote! { __tp_cmd.push_str(#s); });
                }
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(ch) => name.push(ch),
                        None => {
                            return Err(syn::Error::new(
                                fmt.span(),
                                "unclosed `{` in cmd! string (write `{{` for a literal brace)",
                            ));
                        }
                    }
                }
                let quoted = if name.is_empty() {
                    let Some(expr) = args.get(arg_i) else {
                        return Err(syn::Error::new(
                            fmt.span(),
                            "`{}` has no argument (write `{{` for a literal brace)",
                        ));
                    };
                    arg_i += 1;
                    quote! { &::telepatch::sh::quote(&::std::string::ToString::to_string(&#expr)) }
                } else {
                    let ident = syn::parse_str::<Ident>(&name).map_err(|_| {
                        syn::Error::new(
                            fmt.span(),
                            format!(
                                "unsupported placeholder `{{{name}}}`: use `{{}}` with an argument, or `{{identifier}}`"
                            ),
                        )
                    })?;
                    let ident = Ident::new(&ident.to_string(), fmt.span());
                    quote! { &::telepatch::sh::quote(&::std::string::ToString::to_string(&#ident)) }
                };
                parts.push(quote! { __tp_cmd.push_str(#quoted); });
            }
            '}' => {
                return Err(syn::Error::new(
                    fmt.span(),
                    "unmatched `}` in cmd! string (write `}}` for a literal brace)",
                ));
            }
            c => literal.push(c),
        }
    }
    if arg_i != args.len() {
        return Err(syn::Error::new(
            fmt.span(),
            "cmd! has more arguments than `{}` placeholders",
        ));
    }
    if !literal.is_empty() {
        parts.push(quote! { __tp_cmd.push_str(#literal); });
    }
    Ok(quote! {
        ::telepatch::resource::Script::new({
            let mut __tp_cmd = ::std::string::String::new();
            #(#parts)*
            __tp_cmd
        })
    })
}

/// `sh!(host, "cmd {var}", unless = "..", creates = "..", changed_if = "..")`
///
/// Appends a shell op to the host's trace and returns its `OpHandle`.
/// `{var}` interpolates an in-scope variable, shell-quoted; `{{`/`}}` are
/// literal braces. The named arguments interpolate the same way.
#[proc_macro]
pub fn sh(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as ShInput);
    let go = || -> syn::Result<TokenStream2> {
        let host = &input.host;
        let cmd = interpolate(&input.cmd)?;
        let unless = opt(&input.unless)?;
        let creates = opt(&input.creates)?;
        let changed_if = opt(&input.changed_if)?;
        Ok(quote! {
            ::telepatch::sh::shell(&(#host), ::telepatch::sh::ShellSpec {
                cmd: #cmd,
                unless: #unless,
                creates: #creates,
                changed_if: #changed_if,
                undo: ::std::option::Option::None,
                site: ::std::option::Option::Some(::telepatch::trace::Site {
                    file: ::std::file!(),
                    line: ::std::line!(),
                }),
            })
        })
    };
    go().unwrap_or_else(|e| e.to_compile_error()).into()
}

/// Mark a function as a role: its body is bracketed by `RoleBegin`/`RoleEnd`
/// (also on an early return), `--only` skips the body, and the role is
/// listed in the binary's roles. A hidden `const __tp_role_name_<fn>: &str`
/// carries the name.
///
/// The short form is `fn name(h: &Host) { .. }`:
///
/// - `fn` or `async fn`: the role is async either way, so a body under a
///   plain `fn` awaits a fact or another role.
/// - No return type: the role returns nothing. Its body may end in an
///   expression of any type, which is dropped as a statement is, and
///   `return;` leaves it early. A role whose own code can fail writes
///   `-> Result<(), TraceError>` and uses `?`. No other return type is a role.
/// - A first parameter written `&Host`, with no vars type, makes the role
///   generic over the site's vars: it gets one more type parameter, after
///   its own, and any site's host is passed to it. A role that reads the
///   site's vars from the host writes `&Host<Vars>`.
///
/// The long form, `async fn name<V>(h: &Host<V>) -> Result<(), TraceError>`,
/// is the same role written out.
#[proc_macro_attribute]
pub fn role(args: TokenStream, item: TokenStream) -> TokenStream {
    if !args.is_empty() {
        let a = TokenStream2::from(args);
        return syn::Error::new_spanned(a, "#[role] takes no arguments")
            .to_compile_error()
            .into();
    }
    let mut f = syn::parse_macro_input!(item as ItemFn);
    match expand_role(&mut f) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// What a role or a playbook is written to return.
enum Returns {
    /// No return type, or `-> ()`.
    Nothing,
    /// A type whose last path segment is `Result`.
    Result,
}

/// Read the written return type of a role or a playbook (`what`). A macro
/// sees tokens, not types: "a `Result`" is a path that ends in `Result`, so
/// an alias under another name is refused.
fn returns(sig: &Signature, what: &str) -> syn::Result<Returns> {
    let ReturnType::Type(_, ty) = &sig.output else {
        return Ok(Returns::Nothing);
    };
    match &**ty {
        Type::Tuple(t) if t.elems.is_empty() => Ok(Returns::Nothing),
        Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Result") => {
            Ok(Returns::Result)
        }
        other => Err(syn::Error::new_spanned(
            other,
            format!(
                "a {what} returns nothing or a `Result`: write no return type, or `-> Result<(), TraceError>`"
            ),
        )),
    }
}

/// The `Host` of a parameter type written with no vars type (`&Host`,
/// `&telepatch::Host`, `Host`), else `None`.
fn bare_host(ty: &mut Type) -> Option<&mut PathSegment> {
    let ty = match ty {
        Type::Reference(r) => &mut *r.elem,
        other => other,
    };
    let Type::Path(p) = ty else {
        return None;
    };
    if p.qself.is_some() {
        return None;
    }
    let seg = p.path.segments.last_mut()?;
    (seg.ident == "Host" && seg.arguments.is_none()).then_some(seg)
}

/// Does `name` appear as an identifier anywhere in `ts`?
fn mentions(ts: TokenStream2, name: &str) -> bool {
    ts.into_iter().any(|t| match t {
        TokenTree::Ident(i) => i == name,
        TokenTree::Group(g) => mentions(g.stream(), name),
        _ => false,
    })
}

/// Let a body that returns nothing end in an expression of any type: the
/// last expression becomes a statement, as if `;` were written after it. A
/// value that must be used (a fact or a role that was not awaited) is then
/// warned about as it is anywhere else in the body.
fn drop_tail(block: &mut Block) {
    match block.stmts.last_mut() {
        Some(Stmt::Expr(_, semi)) if semi.is_none() => *semi = Some(Default::default()),
        Some(Stmt::Macro(m)) if m.semi_token.is_none() => {
            m.semi_token = Some(Default::default());
        }
        _ => {}
    }
}

/// Make `f` async when it is written as a plain `fn`. Whether it awaits is
/// then not the author's choice of keyword, so the lint about an async
/// function that awaits nothing is not theirs to answer.
fn make_async(f: &mut ItemFn) {
    if f.sig.asyncness.is_none() {
        f.sig.asyncness = Some(Token![async](f.sig.fn_token.span));
        f.attrs
            .push(syn::parse_quote!(#[allow(clippy::unused_async)]));
    }
}

fn expand_role(f: &mut ItemFn) -> syn::Result<TokenStream2> {
    let host = match f.sig.inputs.first() {
        Some(FnArg::Typed(t)) => match &*t.pat {
            Pat::Ident(p) => p.ident.clone(),
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "the first parameter of a role must be a plain identifier (the host)",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                &f.sig,
                "a role takes the host as its first parameter: `fn name(h: &Host)`",
            ));
        }
    };
    let returns = returns(&f.sig, "role")?;
    // A bare `&Host`: one more type parameter, named as the long form names
    // it by hand unless the role already says that name somewhere.
    let vars = if mentions(f.to_token_stream(), "V") {
        "__TpVars"
    } else {
        "V"
    };
    if let Some(FnArg::Typed(t)) = f.sig.inputs.first_mut()
        && let Some(seg) = bare_host(&mut t.ty)
    {
        let vars = Ident::new(vars, seg.ident.span());
        seg.arguments = PathArguments::AngleBracketed(syn::parse_quote!(<#vars>));
        f.sig.generics.params.push(syn::parse_quote!(#vars));
    }
    make_async(f);
    let name = f.sig.ident.to_string();
    if matches!(returns, Returns::Nothing) {
        drop_tail(&mut f.block);
    }
    let block = &f.block;
    let new_block: Block = syn::parse_quote_spanned! { Span::call_site() =>
        {
            let __tp_role = #host.role_enter(#name);
            if !__tp_role.selected() {
                return ::telepatch::role::Skipped::skipped();
            }
            #block
        }
    };
    *f.block = new_block;
    let konst = format_ident!("__tp_role_name_{}", f.sig.ident);
    let listed = format_ident!("__TP_ROLE_LISTED_{}", f.sig.ident);
    let vis = &f.vis;
    Ok(quote! {
        #f
        #[doc(hidden)]
        #[allow(non_upper_case_globals, dead_code)]
        #[::telepatch::__private::linkme::distributed_slice(::telepatch::__private::ROLES)]
        #[linkme(crate = ::telepatch::__private::linkme)]
        static #listed: ::telepatch::role::RoleDef = ::telepatch::role::RoleDef {
            name: #name,
            module: ::core::module_path!(),
        };
        #[doc(hidden)]
        #[allow(non_upper_case_globals, dead_code)]
        #vis const #konst: &str = #name;
    })
}

/// Write a playbook's entry function. On `fn name(h: &Host<Vars>) { .. }`,
/// with or without `async`, returning nothing or `Result<(), TraceError>`,
/// it makes `name` the function `Playbook::new("name", name)` takes: one
/// that owns the host and returns the boxed future the engine polls.
///
/// The body becomes an async function inside `name`, so it awaits roles and
/// facts and `?` returns an error to the engine. In a playbook that returns
/// nothing the body may end in an expression of any type, and `return;`
/// leaves it early. The visibility, the doc comment and the attributes
/// written on the function stay on `name`.
#[proc_macro_attribute]
pub fn playbook(args: TokenStream, item: TokenStream) -> TokenStream {
    if !args.is_empty() {
        let a = TokenStream2::from(args);
        return syn::Error::new_spanned(a, "#[playbook] takes no arguments")
            .to_compile_error()
            .into();
    }
    let f = syn::parse_macro_input!(item as ItemFn);
    match expand_playbook(f) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn expand_playbook(mut f: ItemFn) -> syn::Result<TokenStream2> {
    const SHAPE: &str = "a playbook takes one parameter, the host: `fn name(h: &Host<Vars>)`";
    const HOST: &str =
        "a playbook borrows the host of one site, whose vars it names: `h: &Host<Vars>`";
    if f.sig.inputs.len() > 1 {
        return Err(syn::Error::new_spanned(&f.sig.inputs[1], SHAPE));
    }
    let Some(FnArg::Typed(first)) = f.sig.inputs.first_mut() else {
        return Err(syn::Error::new_spanned(&f.sig, SHAPE));
    };
    let host = match &*first.pat {
        Pat::Ident(p) => p.ident.clone(),
        other => {
            return Err(syn::Error::new_spanned(
                other,
                "the parameter of a playbook must be a plain identifier (the host)",
            ));
        }
    };
    // The entry function owns what the playbook borrows.
    let owned = match &*first.ty {
        Type::Reference(r) => (*r.elem).clone(),
        other => return Err(syn::Error::new_spanned(other, HOST)),
    };
    if bare_host(&mut first.ty).is_some() {
        return Err(syn::Error::new_spanned(&first.ty, HOST));
    }
    let returns = returns(&f.sig, "playbook")?;
    let attrs = std::mem::take(&mut f.attrs);
    let vis = std::mem::replace(&mut f.vis, syn::Visibility::Inherited);
    let name = std::mem::replace(&mut f.sig.ident, format_ident!("__tp_playbook"));
    make_async(&mut f);
    if matches!(returns, Returns::Nothing) {
        drop_tail(&mut f.block);
    }
    let inner = &f.sig.ident;
    let (generics, _, where_clause) = f.sig.generics.split_for_impl();
    let run = match &f.sig.output {
        // Spanned as the written type, so a `Result` that is not the
        // engine's is reported there.
        ReturnType::Type(_, ty) if matches!(returns, Returns::Result) => {
            let inner = Ident::new(&inner.to_string(), ty.span());
            quote_spanned! {ty.span()=>
                ::std::convert::identity::<::std::result::Result<(), ::telepatch::TraceError>>(
                    #inner(&#host).await
                )
            }
        }
        _ => quote! {
            #inner(&#host).await;
            ::std::result::Result::Ok(())
        },
    };
    Ok(quote! {
        #(#attrs)*
        #vis fn #name #generics (#host: #owned) -> ::telepatch::PlaybookFuture #where_clause {
            #f
            ::std::boxed::Box::pin(async move { #run })
        }
    })
}

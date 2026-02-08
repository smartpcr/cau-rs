use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::{format_ident, quote};
use syn::{
    parse::{Parse, ParseStream},
    parse_macro_input, FnArg, Ident, ItemFn, LitStr, Pat, Token, Type,
};

/// Parsed attribute arguments: `name = "ns.fn", description = "..."`.
#[derive(Debug)]
struct RpcHandlerArgs {
    name: LitStr,
    description: LitStr,
}

impl Parse for RpcHandlerArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut name: Option<LitStr> = None;
        let mut description: Option<LitStr> = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let value: LitStr = input.parse()?;

            match key.to_string().as_str() {
                "name" => name = Some(value),
                "description" => description = Some(value),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown attribute key `{other}`, expected `name` or `description`"),
                    ));
                }
            }

            // consume optional trailing comma
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }

        let name = name.ok_or_else(|| {
            syn::Error::new(Span::call_site(), "missing required attribute `name`")
        })?;
        let description = description.ok_or_else(|| {
            syn::Error::new(Span::call_site(), "missing required attribute `description`")
        })?;

        Ok(RpcHandlerArgs { name, description })
    }
}

/// Convert a snake_case identifier to PascalCase.
fn to_pascal_case(s: &str) -> String {
    s.split('_')
        .map(|segment| {
            let mut chars = segment.chars();
            match chars.next() {
                None => String::new(),
                Some(c) => {
                    let upper: String = c.to_uppercase().collect();
                    upper + chars.as_str()
                }
            }
        })
        .collect()
}

/// Extract the type from a typed function argument, returning (param_name, Type).
fn extract_typed_arg(arg: &FnArg) -> syn::Result<(&Pat, &Type)> {
    match arg {
        FnArg::Typed(pat_type) => Ok((&pat_type.pat, &pat_type.ty)),
        FnArg::Receiver(_) => Err(syn::Error::new_spanned(
            arg,
            "rpc_handler functions must not have a `self` parameter",
        )),
    }
}

/// Attribute macro for registering async functions as RPC handlers.
///
/// # Usage
///
/// ```ignore
/// #[rpc_handler(name = "wua.scan_updates", description = "Scan for Windows updates")]
/// async fn scan_updates(ctx: CallContext, args: ScanArgs) -> Result<Vec<UpdateInfo>, RpcError> {
///     // implementation
/// }
/// ```
///
/// This generates:
/// - A `ScanUpdatesHandler` struct
/// - An `impl RpcHandler for ScanUpdatesHandler`
/// - A `register_scan_updates(registry: &FunctionRegistry)` convenience function
#[proc_macro_attribute]
pub fn rpc_handler(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as RpcHandlerArgs);
    let input_fn = parse_macro_input!(item as ItemFn);

    match rpc_handler_impl(args, input_fn) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn rpc_handler_impl(
    args: RpcHandlerArgs,
    input_fn: ItemFn,
) -> syn::Result<proc_macro2::TokenStream> {
    let rpc_name = &args.name;
    let rpc_description = &args.description;

    let fn_name = &input_fn.sig.ident;
    let fn_vis = &input_fn.vis;

    // Validate: must be async
    if input_fn.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            &input_fn.sig.fn_token,
            "rpc_handler function must be async",
        ));
    }

    // Validate: must have exactly 2 parameters
    let params: Vec<_> = input_fn.sig.inputs.iter().collect();
    if params.len() != 2 {
        return Err(syn::Error::new_spanned(
            &input_fn.sig.inputs,
            "rpc_handler function must have exactly 2 parameters: (ctx: CallContext, args: ArgsType)",
        ));
    }

    // Extract the args type (second parameter)
    let (_ctx_pat, _ctx_ty) = extract_typed_arg(params[0])?;
    let (_args_pat, args_ty) = extract_typed_arg(params[1])?;

    // Build the handler struct name in PascalCase
    let fn_name_str = fn_name.to_string();
    let struct_name_str = format!("{}Handler", to_pascal_case(&fn_name_str));
    let struct_name = format_ident!("{}", struct_name_str);

    // Build the register function name
    let register_fn_name = format_ident!("register_{}", fn_name);

    let expanded = quote! {
        // Keep the original function as-is
        #input_fn

        // Generated handler struct
        #fn_vis struct #struct_name;

        #[async_trait::async_trait]
        impl win_rpc_shared::registry::RpcHandler for #struct_name {
            async fn call(
                &self,
                ctx: win_rpc_shared::registry::CallContext,
                args: win_rpc_shared::registry::RawArgs,
            ) -> Result<win_rpc_shared::registry::RawResult, win_rpc_shared::RpcError> {
                let json_str = args.first_json()?;
                let typed_args: #args_ty = serde_json::from_str(json_str)
                    .map_err(|e| win_rpc_shared::RpcError::Serialization(e.to_string()))?;

                let result = #fn_name(ctx, typed_args).await?;

                let json_out = serde_json::to_string(&result)
                    .map_err(|e| win_rpc_shared::RpcError::Serialization(e.to_string()))?;

                Ok(win_rpc_shared::registry::RawResult::from_json(json_out))
            }

            fn info(&self) -> win_rpc_shared::registry::FunctionInfo {
                win_rpc_shared::registry::FunctionInfo {
                    name: #rpc_name.to_string(),
                    description: #rpc_description.to_string(),
                    streaming: false,
                }
            }
        }

        /// Register this handler with the given function registry.
        #fn_vis async fn #register_fn_name(registry: &win_rpc_shared::registry::FunctionRegistry) {
            registry.register(#rpc_name, #struct_name).await;
        }
    };

    Ok(expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_case_conversion() {
        assert_eq!(to_pascal_case("scan_updates"), "ScanUpdates");
        assert_eq!(to_pascal_case("get_system_info"), "GetSystemInfo");
        assert_eq!(to_pascal_case("echo"), "Echo");
        assert_eq!(to_pascal_case("a_b_c"), "ABC");
    }

    #[test]
    fn parse_attr_args() {
        let tokens: proc_macro2::TokenStream =
            syn::parse_str(r#"name = "wua.scan", description = "Scan for updates""#).unwrap();
        let args: RpcHandlerArgs = syn::parse2(tokens).unwrap();
        assert_eq!(args.name.value(), "wua.scan");
        assert_eq!(args.description.value(), "Scan for updates");
    }

    #[test]
    fn parse_attr_args_reversed_order() {
        let tokens: proc_macro2::TokenStream =
            syn::parse_str(r#"description = "Desc", name = "ns.fn""#).unwrap();
        let args: RpcHandlerArgs = syn::parse2(tokens).unwrap();
        assert_eq!(args.name.value(), "ns.fn");
        assert_eq!(args.description.value(), "Desc");
    }

    #[test]
    fn parse_attr_args_missing_name() {
        let tokens: proc_macro2::TokenStream =
            syn::parse_str(r#"description = "Desc""#).unwrap();
        let result: syn::Result<RpcHandlerArgs> = syn::parse2(tokens);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("name"));
    }

    #[test]
    fn parse_attr_args_missing_description() {
        let tokens: proc_macro2::TokenStream =
            syn::parse_str(r#"name = "ns.fn""#).unwrap();
        let result: syn::Result<RpcHandlerArgs> = syn::parse2(tokens);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("description"));
    }

    #[test]
    fn parse_attr_args_unknown_key() {
        let tokens: proc_macro2::TokenStream =
            syn::parse_str(r#"name = "ns.fn", description = "D", foo = "bar""#).unwrap();
        let result: syn::Result<RpcHandlerArgs> = syn::parse2(tokens);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown"));
    }
}

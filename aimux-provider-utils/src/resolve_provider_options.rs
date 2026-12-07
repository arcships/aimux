//! `resolveProviderOptions` (`resolve-provider-options.ts`): read options a
//! model accepts under more than one `providerOptions` namespace.

use std::collections::HashSet;

use serde::de::DeserializeOwned;
use serde_json::Value;

use aimux_provider::AiMuxError;
use aimux_provider::shared::SharedProviderOptions;

use crate::parse_provider_options::parse_provider_options;

/// How options found under several `providerOptions` namespaces are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderOptionsResolution {
    /// Namespaces are aliases: the first present namespace wins as a whole
    /// and later namespaces are ignored.
    First,
    /// Every present namespace is parsed and merged in order, so later
    /// namespaces override earlier ones key by key.
    Merge,
}

/// The resolved options and the namespaces that contributed to them, in
/// resolution order.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedProviderOptions<T> {
    /// `None` when no namespace is present.
    pub options: Option<T>,
    pub namespaces: Vec<String>,
}

/// Parse provider options that a model accepts under more than one
/// `providerOptions` namespace, e.g. a canonical key plus a legacy alias.
///
/// Each present namespace is validated against `T` exactly like
/// [`parse_provider_options`], so an invalid namespace is an error.
///
/// # Errors
///
/// [`AiMuxError::InvalidArgument`] naming the invalid namespace when it does
/// not match `T`.
pub fn resolve_provider_options<T: DeserializeOwned>(
    provider_options: Option<&SharedProviderOptions>,
    namespaces: &[&str],
    resolution: ProviderOptionsResolution,
) -> Result<ResolvedProviderOptions<T>, AiMuxError> {
    let mut merged = serde_json::Map::new();
    let mut matched = Vec::new();
    let mut seen = HashSet::new();
    for namespace in namespaces {
        if !seen.insert(*namespace) {
            continue;
        }
        let Some(parsed) = parse_provider_options::<T>(namespace, provider_options)? else {
            continue;
        };
        if resolution == ProviderOptionsResolution::First {
            return Ok(ResolvedProviderOptions {
                options: Some(parsed),
                namespaces: vec![(*namespace).to_owned()],
            });
        }
        if let Some(options) = provider_options.and_then(|options| options.get(*namespace)) {
            merged.extend(options.clone());
        }
        matched.push((*namespace).to_owned());
    }

    let options = if matched.is_empty() {
        None
    } else {
        Some(
            serde_json::from_value::<T>(Value::Object(merged)).map_err(|error| {
                AiMuxError::InvalidArgument {
                    message: "Invalid argument for parameter providerOptions: invalid resolved provider options".to_owned(),
                    cause: Some(aimux_provider::ErrorCause::source(&error)),
                }
            })?,
        )
    };
    Ok(ResolvedProviderOptions {
        options,
        namespaces: matched,
    })
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use aimux_provider::shared::SharedProviderOptions;

    use super::{ProviderOptionsResolution, resolve_provider_options};

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Options {
        reasoning_effort: Option<String>,
        store: Option<bool>,
        user: Option<String>,
    }

    fn provider_options(value: serde_json::Value) -> SharedProviderOptions {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn first_returns_the_first_present_namespace_and_ignores_later_ones() {
        let options = provider_options(json!({
            "openai": { "reasoningEffort": "high", "store": false },
            "legacy": { "store": true, "user": "u" }
        }));

        let resolved: super::ResolvedProviderOptions<Options> = resolve_provider_options(
            Some(&options),
            &["legacy", "openai"],
            ProviderOptionsResolution::First,
        )
        .unwrap();

        assert_eq!(
            resolved.options,
            Some(Options {
                reasoning_effort: None,
                store: Some(true),
                user: Some("u".into()),
            })
        );
        assert_eq!(resolved.namespaces, ["legacy"]);
    }

    #[test]
    fn merge_combines_namespaces_in_order_and_later_keys_win() {
        let options = provider_options(json!({
            "openai": { "reasoningEffort": "high", "store": false },
            "legacy": { "store": true, "user": "u" }
        }));

        let resolved: super::ResolvedProviderOptions<Options> = resolve_provider_options(
            Some(&options),
            &["openai", "legacy", "openai"],
            ProviderOptionsResolution::Merge,
        )
        .unwrap();

        assert_eq!(
            resolved.options,
            Some(Options {
                reasoning_effort: Some("high".into()),
                store: Some(true),
                user: Some("u".into()),
            })
        );
        assert_eq!(resolved.namespaces, ["openai", "legacy"]);
    }

    #[test]
    fn no_present_namespace_resolves_to_none() {
        let options = provider_options(json!({ "other": { "store": true } }));

        let resolved: super::ResolvedProviderOptions<Options> = resolve_provider_options(
            Some(&options),
            &["openai", "legacy"],
            ProviderOptionsResolution::Merge,
        )
        .unwrap();

        assert_eq!(resolved.options, None);
        assert!(resolved.namespaces.is_empty());
    }

    #[test]
    fn an_invalid_namespace_is_an_error() {
        let options = provider_options(json!({ "openai": { "store": "yes" } }));

        let error = resolve_provider_options::<Options>(
            Some(&options),
            &["openai"],
            ProviderOptionsResolution::First,
        )
        .unwrap_err();

        assert!(
            matches!(&error, aimux_provider::AiMuxError::InvalidArgument { message, .. }
                if message == "Invalid argument for parameter providerOptions: invalid openai provider options"),
            "{error:?}"
        );
    }
}

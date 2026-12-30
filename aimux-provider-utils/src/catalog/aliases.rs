//! External provider IDs used by the community model catalogue.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use super::{endpoints::openai_compatible, package_descriptor_exact};

/// Exact IDs accepted by the by-name provider factory.
#[must_use]
pub fn provider_name_exact(name: &str) -> Option<&'static str> {
    let id = package_descriptor_exact(name)?.id.as_str();
    (id != openai_compatible::PACKAGE_ID).then_some(id)
}

/// Alias keys are raw IDs. For instance, `amazon-bedrock` may target `amazon_bedrock`.
fn parse_provider_aliases(raw_json: &str) -> Result<BTreeMap<String, &'static str>, String> {
    let raw: BTreeMap<String, String> = serde_json::from_str(raw_json)
        .map_err(|err| format!("failed to parse provider_aliases.json: {err}"))?;
    if raw.is_empty() {
        return Err("provider_aliases.json must not be empty".to_string());
    }
    let mut aliases = BTreeMap::new();
    let mut targets = HashSet::new();
    for (from, to) in raw {
        if from.is_empty() {
            return Err("provider_aliases.json contains an empty alias key".to_string());
        }
        if package_descriptor_exact(&from).is_some() {
            return Err(format!("{from} is itself a provider name"));
        }
        let canonical = provider_name_exact(&to)
            .ok_or_else(|| format!("{from} -> {to}: not a provider name"))?;
        if !targets.insert(canonical) {
            return Err(format!("{to} is the target of two aliases"));
        }
        aliases.insert(from, canonical);
    }
    Ok(aliases)
}

fn provider_aliases() -> &'static BTreeMap<String, &'static str> {
    static ALIASES: OnceLock<BTreeMap<String, &'static str>> = OnceLock::new();
    ALIASES.get_or_init(|| {
        parse_provider_aliases(include_str!(concat!(
            env!("OUT_DIR"),
            "/provider_aliases.min.json"
        )))
        .unwrap_or_else(|err| panic!("invalid embedded provider_aliases.json: {err}"))
    })
}

/// The aimux provider name for an anya2a or models.dev provider id: its alias,
/// or the id itself for a registered provider. `None` for any
/// other id; the name is never derived from the spelling.
#[must_use]
pub fn normalize_provider_name(anya2a_id: &str) -> Option<&'static str> {
    provider_aliases()
        .get(anya2a_id)
        .copied()
        .or_else(|| provider_name_exact(anya2a_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn every_alias_names_a_distinct_provider() {
        let parsed = parse_provider_aliases(include_str!("provider_aliases.json"))
            .expect("provider_aliases.json must validate");
        assert_eq!(provider_aliases().len(), parsed.len());
    }

    #[test]
    fn parse_provider_aliases_rejects_malformed_and_conflicting_inputs() {
        assert!(parse_provider_aliases("{not json").is_err());
        assert!(parse_provider_aliases("{}").is_err());
        assert!(parse_provider_aliases(r#"{"": "deepseek"}"#).is_err());
        assert!(parse_provider_aliases(r#"{"deepseek": "openai"}"#).is_err());
        assert!(parse_provider_aliases(r#"{"x": "no_such_provider"}"#).is_err());
        assert!(
            parse_provider_aliases(r#"{"alias-a": "deepseek", "alias-b": "deepseek"}"#).is_err()
        );
    }

    #[test]
    fn minified_aliases_match_source_json() {
        let source: Value = serde_json::from_str(include_str!("provider_aliases.json")).unwrap();
        let compact: Value = serde_json::from_str(include_str!(concat!(
            env!("OUT_DIR"),
            "/provider_aliases.min.json"
        )))
        .unwrap();
        assert_eq!(compact, source);
    }
}

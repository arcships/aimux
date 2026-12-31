//! Registry data and URL templates for OpenAI-compatible presets.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use aimux_provider::AiMuxError;
use serde::Deserialize;

use super::pins;
use crate::provider_support::shared::TransformRequestBody;
use crate::{FetchFunction, HeaderMapOpt, Resolvable, validate_base_url};

/// Usage conversion selected by the registry's `profile.convert_usage` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetUsageProfile {
    Alibaba,
    MoonshotAi,
}

/// How a preset authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    /// `Authorization: Bearer <key>`; the key comes from the settings or from
    /// the descriptor's environment variable.
    ApiKey,
    /// No credential (a local server): no key is resolved and no
    /// `Authorization` header is sent.
    None,
}

/// A native image/video package that overlays a preset's media models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaOverlayKind {
    /// ByteDance Ark media models serve every image and video ID.
    ByteDance,
    /// MiniMax H3 media models serve only their native model IDs.
    MiniMax,
}

/// A template parameter whose value is derived from another parameter: looked
/// up in `map`, else `otherwise` with `{from}` replaced.
#[derive(Debug, Clone)]
pub struct DeriveSpec {
    pub from: String,
    pub map: Vec<(String, String)>,
    pub otherwise: String,
}

/// A parameter of a templated base URL (`{name}` in the template).
#[derive(Debug, Clone)]
pub struct ParamSpec {
    pub name: String,
    /// Environment variables tried in order when the parameter is not given.
    pub env: Vec<String>,
    pub default: Option<String>,
    /// Set for a derived parameter, which the caller cannot give.
    pub derive: Option<DeriveSpec>,
}

/// One row of the embedded provider registry.
#[derive(Debug, Clone)]
pub struct PresetDescriptor {
    pub name: String,
    pub display: String,
    /// Default base URL; a template when `params` is not empty.
    pub base_url: String,
    /// Environment variable of the API key. Optional for [`AuthMode::None`],
    /// where an unset or empty variable sends no credential.
    pub env_var: String,
    pub auth: AuthMode,
    /// Environment variable holding the base URL (local servers).
    pub base_url_env: Option<String>,
    /// The only max-token key the vendor accepts (`"max_tokens"` or
    /// `"max_completion_tokens"`); `None` sends `max_tokens`.
    pub max_tokens_key: Option<String>,
    /// How chat usage is read (`profile.convert_usage`); `None`: the generic
    /// OpenAI-shaped usage.
    pub usage_profile: Option<PresetUsageProfile>,
    pub params: Vec<ParamSpec>,
    /// `(package, version)` of the `ai-sdk-{package}/{version}` user-agent
    /// (`profile.user_agent`). `openai-compatible` by default;
    /// `amazon-bedrock` (Bedrock Mantle) also appends it a second time in
    /// the transport, like `@ai-sdk/amazon-bedrock`'s mantle provider.
    pub user_agent: (&'static str, &'static str),
    /// The chat models that take a `json_schema` response format
    /// (`profile.structured_output_models`: exact ids, or a prefix ending in
    /// `*`). `None`: every model; `[]`: none,
    /// which sends `json_object` with a warning for a schema. Rows of vendors
    /// with an AI SDK package follow its `supportsStructuredOutputs`.
    pub structured_output_models: Option<Vec<String>>,
    /// The native image/video package this row's media models are routed to
    /// (`media_overlay`); `None` keeps the preset's own factories.
    pub media_overlay: Option<MediaOverlayKind>,
}

/// Settings of a preset factory. Every field is optional.
#[derive(Clone, Default)]
pub struct PresetSettings {
    /// The API key. `None` loads the descriptor's environment variable when a
    /// request is made (nothing at all for [`AuthMode::None`]). An explicit
    /// value is used as given, `""` included, and never falls back to the
    /// environment.
    pub api_key: Option<Resolvable<String>>,
    /// Base URL for the API calls; wins over the descriptor's variable and
    /// template. A trailing slash is removed.
    pub base_url: Option<String>,
    /// Extra headers on every request; a `None` value removes the header.
    pub headers: Option<HeaderMapOpt>,
    /// The transport. `None` uses the process default, resolved per request.
    pub fetch: Option<FetchFunction>,
    /// Values of the descriptor's template parameters. Only declared,
    /// non-derived parameters are accepted; a value must be a plain segment
    /// (`A-Z a-z 0-9 . _ -`).
    pub params: HashMap<String, String>,
    /// Rewrites every JSON request body once, before it is sent.
    pub transform_request_body: Option<TransformRequestBody>,
}

impl std::fmt::Debug for PresetSettings {
    /// Never prints the key or header values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresetSettings")
            .field("api_key", &self.api_key)
            .field("base_url", &self.base_url)
            .field(
                "headers",
                &self.headers.as_ref().map(std::collections::HashMap::len),
            )
            .field("fetch", &self.fetch.is_some())
            .field("params", &self.params)
            .field(
                "transform_request_body",
                &self.transform_request_body.is_some(),
            )
            .finish()
    }
}

/// A registry descriptor found by the by-name entry points.
#[derive(Clone, Copy)]
pub struct PresetEntry {
    pub descriptor: &'static PresetDescriptor,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryRow {
    name: String,
    display: String,
    base_url: String,
    #[serde(default, deserialize_with = "registry_optional")]
    env_var: Option<String>,
    #[serde(default, deserialize_with = "registry_optional")]
    auth: Option<String>,
    #[serde(default, deserialize_with = "registry_optional")]
    base_url_env: Option<String>,
    #[serde(default)]
    params: Vec<RegistryParam>,
    #[serde(default)]
    profile: RegistryProfile,
    #[serde(default, deserialize_with = "registry_optional")]
    media_overlay: Option<String>,
}

/// A row's chat settings that differ from the preset defaults.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RegistryProfile {
    #[serde(default, deserialize_with = "registry_optional")]
    max_tokens_key: Option<String>,
    #[serde(default, deserialize_with = "registry_optional")]
    convert_usage: Option<String>,
    #[serde(default, deserialize_with = "registry_optional")]
    user_agent: Option<String>,
    #[serde(default, deserialize_with = "registry_optional")]
    structured_output_models: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryParam {
    name: String,
    #[serde(default, deserialize_with = "registry_optional")]
    env: Option<Vec<String>>,
    #[serde(default, deserialize_with = "registry_optional")]
    default: Option<String>,
    #[serde(default, deserialize_with = "registry_optional")]
    derive: Option<RegistryDerive>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryDerive {
    from: String,
    map: HashMap<String, String>,
    otherwise: String,
}

// Missing optional fields are allowed; explicit null is not a valid value.
fn registry_optional<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn ascii_name(name: &str, letter: fn(&u8) -> bool) -> bool {
    name.as_bytes().split_first().is_some_and(|(first, rest)| {
        letter(first)
            && rest
                .iter()
                .all(|b| letter(b) || b.is_ascii_digit() || *b == b'_')
    })
}

/// Parse and check the registry rows in `json`. Any row that breaks the
/// schema panics with the row's name and the rule it breaks.
fn parse_registry(json: &str) -> Vec<PresetDescriptor> {
    let json: Vec<serde_json::Value> =
        serde_json::from_str(json).expect("invalid registry: expected an array of rows");
    let mut rows: Vec<RegistryRow> = json
        .iter()
        .map(|row| {
            RegistryRow::deserialize(row)
                .unwrap_or_else(|error| panic!("registry row {}: {error}", row["name"]))
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    let identifier = |s: &str| ascii_name(s, u8::is_ascii_lowercase);
    let env_name = |s: &str| ascii_name(s, u8::is_ascii_uppercase);
    let mut seen = HashSet::new();
    let mut descriptors = Vec::with_capacity(rows.len());
    for row in rows {
        let name = row.name.clone();
        let check = |valid: bool, message: &str| assert!(valid, "registry row '{name}': {message}");
        check(identifier(&row.name), "invalid name");
        check(seen.insert(row.name.clone()), "duplicate registry name");
        check(!row.display.is_empty(), "missing display");
        check(
            row.base_url.starts_with("http://") || row.base_url.starts_with("https://"),
            "base_url must start with http(s)://",
        );
        check(row.base_url.is_ascii(), "base_url must be ASCII");
        check(
            !row.base_url.contains(['<', '>', '$']),
            "base_url contains <, > or $",
        );
        let auth = match row.auth.as_deref().unwrap_or("api_key") {
            "api_key" => AuthMode::ApiKey,
            "none" => AuthMode::None,
            value => panic!("registry row '{name}': unknown auth {value:?}"),
        };
        check(
            match auth {
                AuthMode::ApiKey => row.env_var.as_ref().is_some_and(|var| !var.is_empty()),
                AuthMode::None => row.env_var.as_ref().is_none_or(|var| env_name(var)),
            },
            "env_var must be nonempty for api_key and a valid name if present for none",
        );
        check(
            row.base_url_env.as_ref().is_none_or(|var| env_name(var)),
            "invalid base_url_env name",
        );
        // bedrock-mantle-provider.ts:236-240 (getHeaders) names the
        // amazon-bedrock package, not openai-compatible.
        let package = match row.profile.user_agent.as_deref() {
            None => pins::OPENAI_COMPATIBLE,
            Some("amazon-bedrock") => pins::AMAZON_BEDROCK,
            Some(value) => panic!("registry row '{name}': unknown user_agent {value:?}"),
        };
        let user_agent = (package.name, package.version);
        let max_tokens_key = row.profile.max_tokens_key;
        check(
            max_tokens_key
                .as_deref()
                .is_none_or(|key| matches!(key, "max_tokens" | "max_completion_tokens")),
            "invalid max_tokens_key",
        );
        let usage_profile = match row.profile.convert_usage.as_deref() {
            None => None,
            Some("alibaba") => Some(PresetUsageProfile::Alibaba),
            Some("moonshotai") => Some(PresetUsageProfile::MoonshotAi),
            Some(value) => panic!("registry row '{name}': unknown convert_usage {value:?}"),
        };
        let media_overlay = match row.media_overlay.as_deref() {
            None => None,
            Some("bytedance") => Some(MediaOverlayKind::ByteDance),
            Some("minimax") => Some(MediaOverlayKind::MiniMax),
            Some(value) => panic!("registry row '{name}': unknown media_overlay {value:?}"),
        };
        let mut params = Vec::with_capacity(row.params.len());
        for param in row.params {
            check(identifier(&param.name), "bad param name");
            let derive = param.derive.map(|derive| {
                check(
                    param.env.is_none() && param.default.is_none(),
                    "derived param has env/default",
                );
                DeriveSpec {
                    from: derive.from,
                    map: derive.map.into_iter().collect(),
                    otherwise: derive.otherwise,
                }
            });
            params.push(ParamSpec {
                name: param.name,
                env: param.env.unwrap_or_default(),
                default: param.default,
                derive,
            });
        }
        let names: HashSet<&str> = params.iter().map(|param| param.name.as_str()).collect();
        check(names.len() == params.len(), "duplicate param names");
        for param in &params {
            if let Some(derive) = &param.derive {
                check(
                    params
                        .iter()
                        .any(|source| source.name == derive.from && source.derive.is_none()),
                    "derive.from must name a plain param",
                );
            }
        }
        let placeholders: HashSet<&str> = row
            .base_url
            .split('{')
            .skip(1)
            .filter_map(|tail| tail.split_once('}').map(|(name, _)| name))
            .collect();
        check(placeholders == names, "URL placeholders differ from params");
        descriptors.push(PresetDescriptor {
            name: row.name,
            display: row.display,
            base_url: row.base_url,
            env_var: row.env_var.unwrap_or_default(),
            auth,
            base_url_env: row.base_url_env,
            max_tokens_key,
            usage_profile,
            params,
            user_agent,
            structured_output_models: row.profile.structured_output_models,
            media_overlay,
        });
    }
    descriptors
}

fn registry_entries() -> &'static [PresetEntry] {
    static DESCRIPTORS: OnceLock<Vec<PresetDescriptor>> = OnceLock::new();
    static TABLE: OnceLock<Vec<PresetEntry>> = OnceLock::new();
    TABLE.get_or_init(|| {
        DESCRIPTORS
            .get_or_init(|| {
                parse_registry(include_str!(concat!(
                    env!("OUT_DIR"),
                    "/provider_registry.min.json"
                )))
            })
            .iter()
            .map(|descriptor| PresetEntry { descriptor })
            .collect()
    })
}

/// Every preset, in name order. Invalid registry data panics on first use.
pub fn entries() -> impl Iterator<Item = &'static PresetEntry> {
    registry_entries().iter()
}

/// The names of every preset, in order.
pub fn names() -> impl Iterator<Item = &'static str> {
    entries().map(|entry| entry.descriptor.name.as_str())
}

/// The preset called `name`, or `None`; unknown names never fall back.
#[must_use]
pub fn lookup(name: &str) -> Option<&'static PresetEntry> {
    let entries = registry_entries();
    entries
        .binary_search_by(|entry| entry.descriptor.name.as_str().cmp(name))
        .ok()
        .map(|index| &entries[index])
}

/// Validate explicitly supplied parameters before creating the provider.
///
/// # Errors
/// Rejects undeclared or derived parameters and invalid URL segments.
pub fn validate_params(
    descriptor: &PresetDescriptor,
    params: &HashMap<String, String>,
) -> Result<(), AiMuxError> {
    for (name, value) in params {
        let declared = descriptor
            .params
            .iter()
            .find(|spec| &spec.name == name && spec.derive.is_none());
        if declared.is_none() {
            return Err(AiMuxError::invalid_argument(format!(
                "preset '{}' has no template parameter `{name}`; declared parameters: [{}]",
                descriptor.name,
                settable_params(descriptor).join(", ")
            )));
        }
        check_param_value(descriptor, name, value)?;
    }
    Ok(())
}

fn settable_params(descriptor: &PresetDescriptor) -> Vec<&str> {
    descriptor
        .params
        .iter()
        .filter(|spec| spec.derive.is_none())
        .map(|spec| spec.name.as_str())
        .collect()
}

/// A template parameter value must be a plain host or path segment: letters,
/// digits, `.`, `_` and `-`. That keeps a value from adding a path, user
/// information, a port or a query to the URL it is expanded into.
fn check_param_value(
    descriptor: &PresetDescriptor,
    name: &str,
    value: &str,
) -> Result<(), AiMuxError> {
    let plain = !value.is_empty()
        && value.len() <= 253
        && value.chars().any(|c| c != '.')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain {
        Ok(())
    } else {
        Err(AiMuxError::invalid_argument(format!(
            "preset '{}': template parameter `{name}` must be a plain segment \
             (letters, digits, `.`, `_`, `-`; no `/`, `@`, `:`, `?`, `#` or spaces), got {value:?}",
            descriptor.name
        )))
    }
}

/// The base URL a request goes to: the descriptor's base-URL variable, else
/// the template expanded from `explicit`, the environment and the defaults.
///
/// # Errors
/// Rejects missing or invalid parameters and invalid expanded URLs.
pub fn expand_base_url(
    descriptor: &PresetDescriptor,
    explicit: &HashMap<String, String>,
    lookup_env: impl Fn(&str) -> Option<String>,
) -> Result<String, AiMuxError> {
    let env_value = |name: &str| {
        lookup_env(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(var) = descriptor.base_url_env.as_deref()
        && let Some(url) = env_value(var)
    {
        return validate_base_url(&url).map_err(|e| AiMuxError::InvalidArgument {
            message: format!("{var}: {e}"),
            cause: Some(e.into()),
        });
    }

    let mut values: HashMap<&str, String> = HashMap::new();
    for spec in descriptor
        .params
        .iter()
        .filter(|spec| spec.derive.is_none())
    {
        let value = explicit
            .get(&spec.name)
            .cloned()
            .or_else(|| spec.env.iter().find_map(|name| env_value(name)))
            .or_else(|| spec.default.clone())
            .ok_or_else(|| {
                let source = if spec.env.is_empty() {
                    String::new()
                } else {
                    format!(" or set {}", spec.env.join(" / "))
                };
                AiMuxError::invalid_argument(format!(
                    "preset '{}' needs the template parameter `{}`: pass it in `params`{source}, \
                     or pass a concrete `base_url`",
                    descriptor.name, spec.name
                ))
            })?;
        check_param_value(descriptor, &spec.name, &value)?;
        values.insert(&spec.name, value);
    }
    for spec in descriptor.params.iter() {
        let Some(derive) = &spec.derive else { continue };
        let from = values.get(derive.from.as_str()).cloned().ok_or_else(|| {
            AiMuxError::invalid_argument(format!(
                "preset '{}': derived parameter `{}` depends on undeclared `{}`",
                descriptor.name, spec.name, derive.from
            ))
        })?;
        let derived = derive
            .map
            .iter()
            .find(|(key, _)| *key == from)
            .map(|(_, host)| host.clone())
            .unwrap_or_else(|| {
                derive
                    .otherwise
                    .replace(&format!("{{{}}}", derive.from), &from)
            });
        values.insert(&spec.name, derived);
    }

    let mut url = descriptor.base_url.clone();
    for (name, value) in &values {
        url = url.replace(&format!("{{{name}}}"), value);
    }
    if url.chars().any(|c| matches!(c, '{' | '}' | '<' | '>')) {
        return Err(AiMuxError::invalid_argument(format!(
            "preset '{}': base URL {:?} still has an unexpanded placeholder after expanding its \
             parameters",
            descriptor.name, url
        )));
    }
    validate_base_url(&url)
}

/// Resolve a fixed URL for offline replay without reading the environment.
/// Templates with placeholders in the request path cannot be replayed.
#[must_use]
pub fn preset_offline_base_url(descriptor: &PresetDescriptor) -> Option<String> {
    if descriptor.params.is_empty() {
        return Some(descriptor.base_url.clone());
    }
    let (scheme, rest) = descriptor.base_url.split_once("://")?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    if path.is_some_and(|p| p.contains('{')) {
        return None;
    }
    let expanded_host = replace_template_placeholders(host, "aimux-replay-offline")?;
    let url = match path {
        Some(p) => format!("{scheme}://{expanded_host}/{p}"),
        None => format!("{scheme}://{expanded_host}"),
    };
    validate_base_url(&url).ok()
}

fn replace_template_placeholders(input: &str, replacement: &str) -> Option<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let close = after_open.find('}')?;
        out.push_str(replacement);
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn minified_registry_matches_source_json() {
        let source: Value = serde_json::from_str(include_str!("provider_registry.json")).unwrap();
        let compact: Value = serde_json::from_str(include_str!(concat!(
            env!("OUT_DIR"),
            "/provider_registry.min.json"
        )))
        .unwrap();
        assert_eq!(compact, source);
    }

    #[test]
    fn the_table_is_parsed_once_and_shared() {
        let first = lookup("abacus").expect("abacus is a registry row");
        let again = lookup("abacus").expect("abacus is a registry row");
        assert!(std::ptr::eq(first.descriptor, again.descriptor));
        let from_entries = entries()
            .find(|entry| entry.descriptor.name == "abacus")
            .expect("abacus is listed");
        assert!(std::ptr::eq(first.descriptor, from_entries.descriptor));
        assert_eq!(names().count(), entries().count());
    }

    fn registry(rows: serde_json::Value) -> Vec<PresetDescriptor> {
        parse_registry(&rows.to_string())
    }

    fn row(fields: serde_json::Value) -> serde_json::Value {
        let mut row = serde_json::json!({
            "name": "vendor",
            "display": "Vendor",
            "base_url": "https://api.vendor.example/v1",
            "env_var": "VENDOR_API_KEY",
        });
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().cloned().unwrap());
        row
    }

    #[test]
    fn a_valid_row_parses_into_a_descriptor() {
        let descriptors = registry(serde_json::json!([
            row(serde_json::json!({})),
            row(serde_json::json!({
                "name": "local",
                "base_url": "http://localhost:{port}/v1",
                "auth": "none",
                "env_var": "LOCAL_API_KEY",
                "base_url_env": "LOCAL_BASE_URL",
                "params": [{ "name": "port", "default": "8080" }],
                "profile": { "max_tokens_key": "max_completion_tokens" },
            })),
        ]));
        assert_eq!(descriptors.len(), 2);
        let local = &descriptors[0];
        assert_eq!(local.name, "local");
        assert_eq!(local.auth, AuthMode::None);
        assert_eq!(local.base_url_env.as_deref(), Some("LOCAL_BASE_URL"));
        assert_eq!(
            local.max_tokens_key.as_deref(),
            Some("max_completion_tokens")
        );
        assert_eq!(local.params[0].default.as_deref(), Some("8080"));
        let vendor = &descriptors[1];
        assert_eq!(vendor.auth, AuthMode::ApiKey);
        assert_eq!(vendor.env_var, "VENDOR_API_KEY");
    }

    #[test]
    #[should_panic(expected = "registry row 'vendor': duplicate registry name")]
    fn a_name_is_listed_once() {
        registry(serde_json::json!([
            row(serde_json::json!({})),
            row(serde_json::json!({}))
        ]));
    }

    #[test]
    #[should_panic(expected = "registry row 'Vendor-1': invalid name")]
    fn a_name_is_a_lowercase_identifier() {
        registry(serde_json::json!([row(
            serde_json::json!({ "name": "Vendor-1" })
        )]));
    }

    #[test]
    #[should_panic(expected = "base_url must start with http(s)://")]
    fn a_base_url_is_http() {
        registry(serde_json::json!([row(
            serde_json::json!({ "base_url": "ftp://vendor" })
        )]));
    }

    #[test]
    #[should_panic(expected = "unknown auth \"oauth\"")]
    fn auth_is_api_key_or_none() {
        registry(serde_json::json!([row(
            serde_json::json!({ "auth": "oauth" })
        )]));
    }

    #[test]
    #[should_panic(expected = "env_var must be nonempty for api_key")]
    fn an_api_key_row_names_its_variable() {
        registry(serde_json::json!([row(
            serde_json::json!({ "env_var": "" })
        )]));
    }

    #[test]
    #[should_panic(expected = "URL placeholders differ from params")]
    fn every_placeholder_is_a_param() {
        registry(serde_json::json!([row(serde_json::json!({
            "base_url": "https://{region}.vendor.example/v1",
        }))]));
    }

    #[test]
    #[should_panic(expected = "derived param has env/default")]
    fn a_derived_param_has_no_env_or_default() {
        registry(serde_json::json!([row(serde_json::json!({
            "base_url": "https://{region}.{host}/v1",
            "params": [
                { "name": "region", "default": "eu" },
                {
                    "name": "host",
                    "default": "x",
                    "derive": { "from": "region", "map": {}, "otherwise": "vendor.example" },
                },
            ],
        }))]));
    }

    #[test]
    #[should_panic(expected = "registry row \"vendor\"")]
    fn an_explicit_null_is_not_a_value() {
        registry(serde_json::json!([row(
            serde_json::json!({ "env_var": null })
        )]));
    }

    #[test]
    #[should_panic(expected = "registry row \"vendor\"")]
    fn an_unknown_profile_key_is_refused() {
        registry(serde_json::json!([row(
            serde_json::json!({ "profile": { "supports_top_k": "false" } })
        )]));
    }

    #[test]
    fn a_structured_output_model_list_is_read() {
        let descriptors = registry(serde_json::json!([
            row(serde_json::json!({
                "profile": { "structured_output_models": ["model-a"] }
            })),
            row(serde_json::json!({ "name": "other", "profile": {} })),
        ]));
        assert_eq!(descriptors[0].structured_output_models, None);
        assert_eq!(
            descriptors[1].structured_output_models,
            Some(vec!["model-a".to_string()])
        );
    }

    #[test]
    #[should_panic(expected = "registry row \"vendor\"")]
    fn an_unknown_field_is_refused() {
        registry(serde_json::json!([row(
            serde_json::json!({ "region": "eu" })
        )]));
    }
}

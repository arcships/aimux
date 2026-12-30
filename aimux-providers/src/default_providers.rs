//! The built-in providers.
//!
//! The AI SDK ships no vendor list: a caller creates providers with the
//! package factories and hands a map of them to `createProviderRegistry`.
//! aimux knows its vendors, so it does that assembly once, the way a
//! models.dev consumer does: a name selects a factory (a vendor package, or
//! the OpenAI-compatible factory with a row of `provider_registry.json`) and
//! the same few settings go to whichever factory it is.
//!
//! - [`create_provider`] is that one step for one name.
//! - [`default_providers`] is every name with default settings, ready for
//!   `aimux_core::create_provider_registry`.

use std::collections::BTreeMap;
use std::sync::Arc;

use aimux_provider::error::AiMuxError;
use aimux_provider::provider::Provider;
use aimux_provider_utils::catalog::preset::{
    self, MediaOverlayKind, PresetDescriptor, PresetSettings,
};
use aimux_provider_utils::catalog::{self, descriptors, endpoints};

use crate::packages;
use crate::shared::NativeMediaModels;

/// The names [`create_provider`] accepts: the vendor packages, the
/// `open_responses` protocol package, and every registry row, sorted.
#[must_use]
pub fn provider_names() -> Vec<&'static str> {
    let mut names = packages::package_ids();
    names.retain(|name| *name != endpoints::openai_compatible::PACKAGE_ID);
    names
}

/// Create the built-in provider `name` with `settings` (key, base URL, extra
/// headers, transport) applied to its factory. A vendor package wins over a
/// registry row of the same name.
///
/// # Errors
///
/// [`AiMuxError::NoSuchProvider`] for an unknown name (there is no fallback),
/// `InvalidArgument` for a setting the selected factory does not have, and
/// whatever the factory itself reports.
pub fn create_provider(
    name: &str,
    settings: PresetSettings,
) -> Result<Arc<dyn Provider>, AiMuxError> {
    let name = packages::resolve(name, provider_names)?.id.as_str();
    #[cfg(feature = "open-responses")]
    if name == endpoints::open_responses::PACKAGE_ID {
        if !settings.params.is_empty() {
            return Err(AiMuxError::invalid_argument(format!(
                "provider '{name}' has no `params` setting"
            )));
        }
        let base_url = settings
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                AiMuxError::invalid_argument(format!(
                    "provider '{name}' requires a non-empty `baseUrl` setting"
                ))
            })?;
        let provider = crate::open_responses::create_open_responses(
            crate::open_responses::OpenResponsesProviderSettings {
                api_key: settings.api_key,
                headers: settings
                    .headers
                    .map(aimux_provider_utils::Resolvable::Value),
                fetch: settings.fetch,
                transform_request_body: settings.transform_request_body,
                ..crate::open_responses::OpenResponsesProviderSettings::new(name, base_url)
            },
        )?;
        return Ok(Arc::new(provider));
    }
    if let Some(factory) = native_factory(name) {
        if !settings.params.is_empty() {
            return Err(unsupported(name, "params"));
        }
        return factory(name, settings, None);
    }
    if let Some(entry) = preset::lookup(name) {
        return create_preset_provider(entry.descriptor, settings);
    }
    Err(packages::unknown(name, provider_names))
}

type ProviderResult = Result<Arc<dyn Provider>, AiMuxError>;

pub(crate) struct MediaFactory {
    pub(crate) models: NativeMediaModels,
    create: fn(&PresetDescriptor, PresetSettings) -> ProviderResult,
}

pub(crate) fn media_factory(kind: Option<MediaOverlayKind>) -> Option<MediaFactory> {
    match kind {
        #[cfg(any(feature = "bytedance-image", feature = "bytedance-video"))]
        Some(MediaOverlayKind::ByteDance) => Some(MediaFactory {
            models: &[
                #[cfg(feature = "bytedance-image")]
                (aimux_provider_utils::ModalityKind::ImageModel, |_| true),
                #[cfg(feature = "bytedance-video")]
                (aimux_provider_utils::ModalityKind::VideoModel, |_| true),
            ],
            create: |_, settings| {
                Ok(Arc::new(crate::bytedance::create_bytedance(
                    crate::bytedance::ByteDanceProviderSettings {
                        api_key: settings.api_key,
                        base_url: settings.base_url,
                        headers: settings.headers,
                        fetch: settings.fetch,
                        transform_request_body: settings.transform_request_body,
                        name: None,
                    },
                )?))
            },
        }),
        #[cfg(any(feature = "minimax-image", feature = "minimax-video"))]
        Some(MediaOverlayKind::MiniMax) => Some(MediaFactory {
            models: &[
                #[cfg(feature = "minimax-image")]
                (aimux_provider_utils::ModalityKind::ImageModel, |id| {
                    crate::minimax::IMAGE_MODEL_IDS.contains(&id)
                }),
                #[cfg(feature = "minimax-video")]
                (aimux_provider_utils::ModalityKind::VideoModel, |id| {
                    crate::minimax::VIDEO_MODEL_IDS.contains(&id)
                }),
            ],
            create: |descriptor, settings| {
                Ok(Arc::new(crate::minimax::create_minimax(
                    crate::minimax::MiniMaxProviderSettings {
                        base_url: settings
                            .base_url
                            .or_else(|| Some(descriptor.base_url.clone())),
                        api_key: settings.api_key,
                        headers: settings.headers,
                        name: Some(descriptor.name.clone()),
                        fetch: settings.fetch,
                    },
                )?))
            },
        }),
        _ => None,
    }
}

fn create_preset_provider(
    descriptor: &'static PresetDescriptor,
    settings: PresetSettings,
) -> ProviderResult {
    let media = media_factory(descriptor.media_overlay);
    #[cfg(feature = "preset")]
    {
        let Some(factory) = media else {
            return Ok(Arc::new(crate::preset::create(&descriptor.name, settings)?));
        };
        let base = Arc::new(crate::preset::create(&descriptor.name, settings.clone())?);
        let provider = (factory.create)(descriptor, settings)?;
        Ok(Arc::new(crate::shared::media_overlay::MediaOverlay::new(
            base,
            provider,
            factory.models,
        )))
    }
    #[cfg(not(feature = "preset"))]
    {
        let factory = media.ok_or_else(|| packages::not_compiled(&descriptor.name))?;
        preset::validate_params(descriptor, &settings.params)?;
        (factory.create)(descriptor, settings)
    }
}

fn unsupported(name: &str, field: &str) -> AiMuxError {
    AiMuxError::invalid_argument(format!("provider '{name}' has no `{field}` setting"))
}

type NativeFactory = fn(&str, PresetSettings, Option<String>) -> ProviderResult;

pub(crate) fn native_factory(name: &str) -> Option<NativeFactory> {
    macro_rules! package {
        ($module:ident, $create:ident, $settings:ident) => {
            |id, settings, name| {
                if settings.transform_request_body.is_some() {
                    return Err(unsupported(id, "transform_request_body"));
                }
                Ok(Arc::new(crate::$module::$create(crate::$module::$settings {
                    api_key: settings.api_key,
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    name,
                })?))
            }
        };
        ($module:ident, $create:ident, $settings:ident, transform $(, $defaults:expr)?) => {
            |_, settings, name| {
                Ok(Arc::new(crate::$module::$create(crate::$module::$settings {
                    api_key: settings.api_key,
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    name,
                    transform_request_body: settings.transform_request_body,
                    $(..$defaults)?
                })?))
            }
        };
        ($module:ident, $create:ident, $settings:ident, string_key $(, $defaults:expr)?) => {
            |id, settings, _| {
                if settings.transform_request_body.is_some() {
                    return Err(unsupported(id, "transform_request_body"));
                }
                let api_key = match settings.api_key {
                    Some(aimux_provider_utils::Resolvable::Value(key)) => Some(key),
                    None => None,
                    Some(_) => return Err(unsupported(id, "resolvable api_key")),
                };
                Ok(Arc::new(crate::$module::$create(crate::$module::$settings {
                    api_key,
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    $(..$defaults)?
                })?))
            }
        };
    }

    Some(match name {
        #[cfg(feature = "bedrock")]
        "amazon_bedrock" => |_, settings, _| {
            Ok(Arc::new(crate::bedrock::create_amazon_bedrock(
                crate::bedrock::AmazonBedrockProviderSettings {
                    api_key: settings.api_key,
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    transform_request_body: settings.transform_request_body,
                    ..Default::default()
                },
            )?))
        },
        "anthropic" => package!(
            anthropic,
            create_anthropic,
            AnthropicProviderSettings,
            string_key,
            Default::default()
        ),
        #[cfg(feature = "cohere")]
        "cohere" => package!(
            cohere,
            create_cohere,
            CohereProviderSettings,
            string_key,
            Default::default()
        ),
        #[cfg(feature = "deepseek")]
        "deepseek" => package!(
            deepseek,
            create_deepseek,
            DeepSeekProviderSettings,
            string_key
        ),
        "google" => package!(
            google,
            create_google,
            GoogleProviderSettings,
            string_key,
            Default::default()
        ),
        #[cfg(feature = "groq")]
        "groq" => package!(groq, create_groq, GroqProviderSettings, string_key),
        #[cfg(feature = "mistral")]
        "mistral" => package!(
            mistral,
            create_mistral,
            MistralProviderSettings,
            string_key,
            Default::default()
        ),
        "openai" => package!(
            openai,
            create_openai,
            OpenAIProviderSettings,
            string_key,
            Default::default()
        ),
        #[cfg(feature = "xai")]
        "xai" => package!(
            xai,
            create_xai,
            XAIProviderSettings,
            string_key,
            Default::default()
        ),
        #[cfg(any(feature = "elevenlabs-speech", feature = "elevenlabs-transcription"))]
        "elevenlabs" => package!(
            elevenlabs,
            create_elevenlabs,
            ElevenLabsProviderSettings,
            transform,
            Default::default()
        ),
        #[cfg(feature = "huggingface")]
        "huggingface" => package!(
            huggingface,
            create_huggingface,
            HuggingFaceProviderSettings,
            transform
        ),
        #[cfg(any(feature = "voyage-embedding", feature = "voyage-reranking"))]
        "voyage" => package!(voyage, create_voyage, VoyageProviderSettings, transform),
        #[cfg(feature = "assemblyai")]
        "assemblyai" => package!(assemblyai, create_assemblyai, AssemblyAIProviderSettings),
        #[cfg(feature = "black-forest-labs")]
        "black_forest_labs" => package!(
            black_forest_labs,
            create_black_forest_labs,
            BlackForestLabsProviderSettings
        ),
        #[cfg(any(feature = "cartesia-speech", feature = "cartesia-transcription"))]
        "cartesia" => package!(cartesia, create_cartesia, CartesiaProviderSettings),
        #[cfg(feature = "deepgram")]
        "deepgram" => package!(deepgram, create_deepgram, DeepgramProviderSettings),
        #[cfg(feature = "exa-ai")]
        "exa_ai" => package!(exa_ai, create_exa_ai, ExaAiProviderSettings),
        #[cfg(any(
            feature = "fal-image",
            feature = "fal-video",
            feature = "fal-transcription"
        ))]
        "fal" => package!(fal, create_fal, FalProviderSettings),
        #[cfg(feature = "firecrawl")]
        "firecrawl" => package!(firecrawl, create_firecrawl, FirecrawlProviderSettings),
        #[cfg(feature = "gladia")]
        "gladia" => package!(gladia, create_gladia, GladiaProviderSettings),
        #[cfg(feature = "hume")]
        "hume" => package!(hume, create_hume, HumeProviderSettings),
        #[cfg(feature = "jina-ai")]
        "jina_ai" => package!(jina_ai, create_jina_ai, JinaAiProviderSettings),
        #[cfg(feature = "klingai")]
        "klingai" => package!(klingai, create_klingai, KlingAIProviderSettings),
        #[cfg(feature = "linkup")]
        "linkup" => package!(linkup, create_linkup, LinkupProviderSettings),
        #[cfg(feature = "lmnt")]
        "lmnt" => package!(lmnt, create_lmnt, LMNTProviderSettings),
        #[cfg(feature = "luma")]
        "luma" => package!(luma, create_luma, LumaProviderSettings),
        #[cfg(any(feature = "parallel-ai-search", feature = "parallel-ai-decision"))]
        "parallel_ai" => package!(parallel_ai, create_parallel_ai, ParallelAiProviderSettings),
        #[cfg(any(feature = "prodia-image", feature = "prodia-video"))]
        "prodia" => package!(prodia, create_prodia, ProdiaProviderSettings),
        #[cfg(feature = "recraft")]
        "recraft" => package!(recraft, create_recraft, RecraftProviderSettings),
        #[cfg(any(feature = "replicate-image", feature = "replicate-video"))]
        "replicate" => package!(replicate, create_replicate, ReplicateProviderSettings),
        #[cfg(feature = "revai")]
        "revai" => package!(revai, create_revai, RevaiProviderSettings),
        #[cfg(feature = "runwayml")]
        "runwayml" => package!(runwayml, create_runwayml, RunwaymlProviderSettings),
        #[cfg(feature = "searxng")]
        "searxng" => package!(searxng, create_searxng, SearxngProviderSettings),
        #[cfg(feature = "serper")]
        "serper" => package!(serper, create_serper, SerperProviderSettings),
        #[cfg(feature = "stability")]
        "stability" => package!(stability, create_stability, StabilityProviderSettings),
        #[cfg(feature = "tavily")]
        "tavily" => package!(tavily, create_tavily, TavilyProviderSettings),
        #[cfg(feature = "tinyfish")]
        "tinyfish" => package!(tinyfish, create_tinyfish, TinyfishProviderSettings),
        #[cfg(feature = "you-com")]
        "you_com" => package!(you_com, create_you_com, YouComProviderSettings),
        #[cfg(feature = "typesafe")]
        "jev" => |id, settings, _| {
            if settings.transform_request_body.is_some() {
                return Err(unsupported(id, "transform_request_body"));
            }
            Ok(Arc::new(crate::jev::JevProvider::from_settings(
                settings.api_key,
                settings.base_url,
                settings.headers,
                settings.fetch,
                crate::DecisionProbabilitySource::Native,
            )?))
        },
        #[cfg(feature = "typesafe")]
        "typesafe" => |id, settings, _| {
            if settings.transform_request_body.is_some() {
                return Err(unsupported(id, "transform_request_body"));
            }
            Ok(Arc::new(crate::jev::create_typesafe_ai(
                crate::jev::TypeSafeAiProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    api_key: settings.api_key,
                },
            )?))
        },
        "azure" => |id, settings, _| {
            if settings.transform_request_body.is_some() {
                return Err(unsupported(id, "transform_request_body"));
            }
            Ok(Arc::new(crate::azure::create_azure(
                crate::azure::AzureOpenAIProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    api_key: settings.api_key,
                    ..Default::default()
                },
            )?))
        },
        #[cfg(feature = "google-pse")]
        "google_pse" => |id, settings, _| {
            if settings.transform_request_body.is_some() {
                return Err(unsupported(id, "transform_request_body"));
            }
            Ok(Arc::new(crate::google_pse::create_google_pse(
                crate::google_pse::GooglePseProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    api_key: settings.api_key,
                    ..Default::default()
                },
            )?))
        },
        #[cfg(feature = "aws-polly")]
        "aws_polly" => |id, settings, _| {
            if settings.api_key.is_some() {
                return Err(unsupported(id, "api_key"));
            }
            if settings.transform_request_body.is_some() {
                return Err(unsupported(id, "transform_request_body"));
            }
            Ok(Arc::new(crate::aws_polly::create_aws_polly(
                crate::aws_polly::AwsPollyProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    ..Default::default()
                },
            )?))
        },
        #[cfg(feature = "dataforseo")]
        "dataforseo" => |id, settings, _| {
            if settings.api_key.is_some() {
                return Err(unsupported(id, "api_key"));
            }
            if settings.transform_request_body.is_some() {
                return Err(unsupported(id, "transform_request_body"));
            }
            Ok(Arc::new(crate::dataforseo::create_dataforseo(
                crate::dataforseo::DataforseoProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    ..Default::default()
                },
            )?))
        },
        "google_vertex" => |_, settings, _| {
            Ok(Arc::new(crate::vertex::create_google_vertex(
                crate::vertex::VertexProviderSettings {
                    api_key: settings.api_key,
                    base_url: settings.base_url,
                    headers: settings.headers.map(Into::into),
                    fetch: settings.fetch,
                    transform_request_body: settings.transform_request_body,
                    ..Default::default()
                },
            )?))
        },
        "anthropic_aws" => |id, settings, _| {
            if settings.api_key.is_some() {
                return Err(unsupported(id, "api_key"));
            }
            Ok(Arc::new(crate::anthropic_aws::create_anthropic_aws(
                crate::anthropic_aws::AnthropicAwsProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    transform_request_body: settings.transform_request_body,
                    ..Default::default()
                },
            )?))
        },
        "codex" => |id, settings, _| {
            if settings.api_key.is_some() {
                return Err(unsupported(id, "api_key"));
            }
            Ok(Arc::new(crate::codex::create_codex(
                crate::codex::CodexProviderSettings {
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    transform_request_body: settings.transform_request_body,
                    ..Default::default()
                },
            )?))
        },
        _ => return None,
    })
}

/// The environment variable `name`'s API key is read from when
/// [`create_provider`] gets no `api_key`: the vendor package's key variable,
/// or the registry row's `env_var`. `None` for an unknown name, for a
/// registry row without a variable, and for the packages whose `api_key`
/// setting has no variable (`searxng`) or that take no `api_key` at all
/// (`anthropic_aws`, `aws_polly`, `codex`, `dataforseo`).
///
/// Hosts that let a caller pick a key by variable name (the aimux-web
/// console's `env:VAR`) use it to allow only the provider's own variable.
#[must_use]
pub fn provider_api_key_env(name: &str) -> Option<&'static str> {
    packages::compiled_descriptor(name).and_then(|descriptor| descriptor.api_key_env.as_deref())
}

/// The endpoint `name`'s factory calls when [`create_provider`] gets no
/// `base_url` and no base-URL variable is set: the vendor package's default
/// base URL, or the registry row's `base_url`. `None` for an unknown name and
/// where the endpoint is not one fixed URL: built from settings (a region,
/// resource, project or a registry row's template parameters) or read only
/// from the environment.
///
/// Hosts that let a caller choose the base URL (the aimux-web console) use it
/// to tell the provider's own endpoint from one the caller picked.
#[must_use]
pub fn provider_default_base_url(name: &str) -> Option<&'static str> {
    packages::compiled_descriptor(name).and_then(packages::default_base_url)
}

/// Whether `name` may read credentials other than its `api_key` setting from
/// the process environment: the packages whose authentication or request
/// settings include ambient vendor credentials (AWS SigV4 credentials, the
/// Azure resource name and Entra token, the Vertex access token and project,
/// the Codex sign-in, the DataForSEO login, the Google PSE search-engine ID
/// and key). An empty `api_key` does not stop those reads, so a host that lets
/// a caller choose a base URL must not call these packages at it.
///
/// `canonical_package_id` normalizes hyphenated package spellings first.
#[must_use]
pub fn provider_reads_ambient_credentials(name: &str) -> bool {
    let name = descriptors::canonical_package_id(name);
    descriptors::native_reads_ambient_credentials(name)
}

/// Every built-in provider with default settings, keyed by name: pass it to
/// `aimux_core::create_provider_registry`, after adding or replacing entries
/// as needed.
///
/// No entry can fail to be created. Keys are read per request, so a missing
/// key fails the call that needs it. The `openai` and `anthropic` packages
/// read `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` once, here, as the AI SDK
/// does when a provider is created; an invalid value fails each call of that
/// provider with `InvalidArgument` naming the variable, not this function.
/// Registry rows read their base-URL variables per request.
#[must_use]
pub fn default_providers() -> BTreeMap<String, Arc<dyn Provider>> {
    provider_names()
        .into_iter()
        .filter(|name| {
            catalog::package_descriptor_exact(name)
                .is_some_and(|descriptor| descriptor.supports_default_instance)
        })
        .map(|name| {
            let provider = create_provider(name, PresetSettings::default())
                .expect("default settings have nothing a factory can reject");
            (name.to_string(), provider)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sets an environment variable for the test's duration and restores
    /// the previous value on drop.
    struct EnvVar(&'static str, Option<std::ffi::OsString>);

    impl EnvVar {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            // SAFETY: the tests touching these variables are `#[serial]`.
            unsafe { std::env::set_var(name, value) };
            Self(name, previous)
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            unsafe {
                match &self.1 {
                    Some(value) => std::env::set_var(self.0, value),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }

    /// An invalid `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` does not fail
    /// creating the default providers. Each call of that provider reports it
    /// instead, as the AI SDK's factories read the variable without failing
    /// (openai@4.0.83 `openai-provider.ts:207-215`, anthropic@4.0.71
    /// `anthropic-provider.ts:127-133`) and the first request rejects the URL.
    #[tokio::test]
    #[serial_test::serial]
    async fn an_invalid_env_base_url_fails_each_call_not_creation() {
        let _openai = EnvVar::set("OPENAI_BASE_URL", "not a url");
        let _anthropic = EnvVar::set("ANTHROPIC_BASE_URL", "not a url");
        let _openai_key = EnvVar::set("OPENAI_API_KEY", "test-key");
        let _anthropic_key = EnvVar::set("ANTHROPIC_API_KEY", "test-key");
        let providers = default_providers();
        for (name, var) in [
            ("openai", "OPENAI_BASE_URL"),
            ("anthropic", "ANTHROPIC_BASE_URL"),
        ] {
            let model = providers[name].language_model("some-model").unwrap();
            let options = aimux_provider::options::CallOptions::new(vec![
                aimux_provider::language_model_message::LanguageModelMessage::user_text("hi"),
            ]);
            let error = model.do_generate(&options).await.expect_err(name);
            assert!(
                matches!(&error, AiMuxError::InvalidArgument { message, .. } if message.starts_with(var)),
                "{name}: {error:?}"
            );
        }
        let _ = create_provider("openai", PresetSettings::default()).unwrap();
    }

    /// A misspelled name lists every name `create_provider` accepts, the
    /// vendor packages included, not only the registry rows.
    #[test]
    fn an_unknown_name_lists_every_built_in_provider() {
        let Err(AiMuxError::NoSuchProvider {
            provider_id,
            available_providers,
            ..
        }) = create_provider("opeanai", PresetSettings::default())
        else {
            panic!("expected NoSuchProvider");
        };
        assert_eq!(provider_id, "opeanai");
        assert_eq!(available_providers, provider_names());
        assert!(available_providers.iter().any(|name| name == "openai"));
    }

    /// The key variable is the one each factory reads with no `api_key`:
    /// the package's own constant, else the registry row's `env_var`.
    #[test]
    fn provider_api_key_env_names_the_variable_the_factory_reads() {
        assert_eq!(provider_api_key_env("openai"), Some("OPENAI_API_KEY"));
        assert_eq!(provider_api_key_env("groq"), Some("GROQ_API_KEY"));
        assert_eq!(
            provider_api_key_env("google"),
            Some("GOOGLE_GENERATIVE_AI_API_KEY")
        );
        assert_eq!(
            provider_api_key_env("amazon_bedrock"),
            Some("AWS_BEARER_TOKEN_BEDROCK")
        );
        assert_eq!(provider_api_key_env("fal"), Some("FAL_KEY"));
        // Registry rows.
        assert_eq!(
            provider_api_key_env("openrouter"),
            Some("OPENROUTER_API_KEY")
        );
        assert_eq!(provider_api_key_env("ollama"), Some("OLLAMA_API_KEY"));
        // Every package that takes a key names its variable; the rest none.
        let keyless = [
            "anthropic_aws",
            "aws_polly",
            "codex",
            "dataforseo",
            "searxng",
        ];
        for name in provider_names()
            .into_iter()
            .filter(|name| descriptors::is_native_package(name))
        {
            assert_eq!(
                provider_api_key_env(name).is_some(),
                !keyless.contains(&name),
                "{name}"
            );
        }
        // A registry row without a variable, and an unknown name.
        let without = preset::entries()
            .find(|entry| entry.descriptor.env_var.is_empty())
            .map(|entry| entry.descriptor.name.as_str());
        if let Some(name) = without {
            assert_eq!(provider_api_key_env(name), None, "{name}");
        }
        assert_eq!(provider_api_key_env("no-such-provider"), None);
    }

    /// The default endpoint is the package constant or the registry row's
    /// URL; a URL built from settings has none.
    #[test]
    fn provider_default_base_url_is_the_factorys_fixed_endpoint() {
        assert_eq!(
            provider_default_base_url("openai"),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(
            provider_default_base_url("groq"),
            Some("https://api.groq.com/openai/v1")
        );
        assert_eq!(
            provider_default_base_url("openrouter"),
            Some("https://openrouter.ai/api/v1")
        );
        for name in [
            "amazon_bedrock",
            "anthropic_aws",
            "aws_polly",
            "azure",
            "codex",
            "google_vertex",
            "searxng",
            // A registry row with template parameters.
            "bedrock_mantle",
            "no-such-provider",
        ] {
            assert_eq!(provider_default_base_url(name), None, "{name}");
        }
    }

    /// Providers and their models report the V4 specification version, as
    /// the AI SDK's `ProviderV4` and model V4 interfaces do: vendor packages
    /// and registry rows from `create_provider` and `default_providers`.
    #[test]
    fn providers_and_models_report_specification_version_v4() {
        for (name, model_id) in [("openai", "gpt-4o"), ("fireworks", "some-model")] {
            let provider = create_provider(name, PresetSettings::default()).unwrap();
            assert_eq!(provider.specification_version(), "v4", "{name}");
            let model = provider.language_model(model_id).unwrap();
            assert_eq!(model.specification_version(), "v4", "{name}");
        }
        let openai = create_provider("openai", PresetSettings::default()).unwrap();
        let files = openai.files().expect("openai offers files");
        assert_eq!(files.specification_version(), "v4");

        let defaults = default_providers();
        let openai_default = defaults.get("openai").expect("openai in default_providers");
        assert_eq!(openai_default.specification_version(), "v4");
        let model = openai_default.language_model("gpt-4o").unwrap();
        assert_eq!(model.specification_version(), "v4");

        let typesafe_default = defaults
            .get("typesafe")
            .expect("typesafe in default_providers");
        assert_eq!(typesafe_default.specification_version(), "v4");
        assert_eq!(
            typesafe_default
                .decision_model("jev-latest")
                .expect("typesafe offers decision")
                .unwrap()
                .provider(),
            "typesafe.decision"
        );
    }

    #[tokio::test]
    async fn typesafe_and_jev_construct_and_decide_through_builtin_factory_with_injected_fetch() {
        use crate::test_support::mock_fetch::{Canned, MockFetch};
        use aimux_provider::decision_model::{DecisionAnswer, DecisionCallOptions};
        use aimux_provider_utils::Resolvable;
        use serde_json::json;
        use std::collections::HashMap;

        assert!(provider_names().contains(&"typesafe"));
        assert!(provider_names().contains(&"jev"));
        assert_eq!(
            provider_api_key_env("typesafe"),
            Some("TYPESAFE_AI_API_KEY")
        );
        assert_eq!(provider_api_key_env("jev"), Some("TYPESAFE_API_KEY"));
        assert_eq!(
            provider_default_base_url("typesafe"),
            Some("https://api.typesafe.ai/v1")
        );
        assert_eq!(
            provider_default_base_url("jev"),
            Some("https://api.typesafe.ai/v1/systemone")
        );

        let wire_response = json!({
            "model": "jev-1.16.0",
            "answers": { "ok": { "type": "noul", "noul": 0.88 } },
            "usage": { "input_tokens": 12, "output_tokens": 2 }
        });
        let decide_opts: DecisionCallOptions = serde_json::from_value(json!({
            "state": [{ "type": "text", "text": "hello" }],
            "questions": { "ok": { "type": "boolean", "instructions": "is it ok?" } }
        }))
        .unwrap();

        // 1. Canonical "typesafe" built-in factory construction + injected fetch decision call.
        let ts_fetch = MockFetch::new(vec![Canned::json(&wire_response)]);
        let ts_provider = create_provider(
            "typesafe",
            PresetSettings {
                api_key: Some(Resolvable::Value("ts-secret".into())),
                base_url: Some("https://ts.example/v1/".into()),
                headers: Some(HashMap::from([(
                    "x-custom".into(),
                    Some("ts-header".into()),
                )])),
                fetch: Some(ts_fetch.transport()),
                ..Default::default()
            },
        )
        .unwrap();
        let ts_model = ts_provider
            .decision_model("jev-1.16.0")
            .expect("typesafe offers decision")
            .unwrap();
        assert_eq!(ts_model.provider(), "typesafe.decision");
        let ts_res = ts_model.do_decide(&decide_opts).await.unwrap();
        assert_eq!(
            ts_res.answers["ok"],
            DecisionAnswer::Boolean { probability: 0.88 }
        );
        let ts_seen = ts_fetch.seen();
        assert_eq!(ts_seen.len(), 1);
        assert_eq!(ts_seen[0].url, "https://ts.example/v1/systemone");
        assert_eq!(ts_seen[0].headers["authorization"], "Bearer ts-secret");
        assert_eq!(ts_seen[0].headers["x-custom"], "ts-header");
        assert_eq!(
            ts_seen[0].headers["user-agent"],
            "ai-sdk-typesafe-ai/3.0.58 ai-sdk-provider-utils/5.0.98"
        );

        // 2. Backwards-compatible "jev" alias through the same built-in factory + injected fetch.
        let jev_fetch = MockFetch::new(vec![Canned::json(&wire_response)]);
        let jev_provider = create_provider(
            "jev",
            PresetSettings {
                api_key: Some(Resolvable::Value("jev-secret".into())),
                base_url: Some("https://jev.example/v1/systemone".into()),
                fetch: Some(jev_fetch.transport()),
                ..Default::default()
            },
        )
        .unwrap();
        let jev_model = jev_provider
            .decision_model("jev-1.16.0")
            .expect("jev offers decision")
            .unwrap();
        assert_eq!(jev_model.provider(), "jev");
        let jev_res = jev_model.do_decide(&decide_opts).await.unwrap();
        assert_eq!(
            jev_res.answers["ok"],
            DecisionAnswer::Boolean { probability: 0.88 }
        );
        let jev_seen = jev_fetch.seen();
        assert_eq!(jev_seen.len(), 1);
        assert_eq!(jev_seen[0].url, "https://jev.example/v1/systemone");
        assert_eq!(jev_seen[0].headers["authorization"], "Bearer jev-secret");
    }
}

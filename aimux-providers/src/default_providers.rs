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
use aimux_provider_utils::catalog::preset::{MediaOverlayKind, PresetDescriptor, PresetSettings};
use aimux_provider_utils::catalog::{descriptors, endpoints};
use aimux_provider_utils::{ModalityKind, PackageKind};

use crate::packages::{self, Factory, Package};
use crate::shared::NativeMediaModels;

/// The names [`create_provider`] accepts: the vendor packages, the
/// `open_responses` protocol package, and every registry row, sorted.
#[must_use]
pub fn provider_names() -> Vec<&'static str> {
    packages::compiled_packages()
        .iter()
        .map(Package::id)
        .filter(|id| *id != endpoints::openai_compatible::PACKAGE_ID)
        .collect()
}

/// Create the built-in provider `name` with `settings` (key, base URL, extra
/// headers, transport) applied to its factory. A vendor package wins over a
/// registry row of the same name.
///
/// # Errors
///
/// [`AiMuxError::NoSuchProvider`] for an unknown name,
/// [`AiMuxError::UnsupportedFunctionality`] for a disabled provider,
/// `InvalidArgument` for a setting the selected factory does not have, and
/// whatever the factory itself reports.
pub fn create_provider(
    name: &str,
    settings: PresetSettings,
) -> Result<Arc<dyn Provider>, AiMuxError> {
    packages::resolve(name, provider_names)?.create(settings, None)
}

impl Package {
    pub(crate) fn create(&self, settings: PresetSettings, name: Option<String>) -> ProviderResult {
        let id = self.id();
        if self.descriptor.kind != PackageKind::Preset && !settings.params.is_empty() {
            return Err(unsupported(id, "params"));
        }
        match &self.factory {
            Factory::Native(factory) => (factory.create)(id, settings, name),
            #[cfg(feature = "open-responses")]
            Factory::OpenResponses => {
                let base_url = self.protocol_base_url(settings.base_url.as_deref())?.trim();
                let provider = crate::open_responses::create_open_responses(
                    crate::open_responses::OpenResponsesProviderSettings {
                        api_key: settings.api_key,
                        headers: settings
                            .headers
                            .map(aimux_provider_utils::Resolvable::Value),
                        fetch: settings.fetch,
                        transform_request_body: settings.transform_request_body,
                        ..crate::open_responses::OpenResponsesProviderSettings::new(
                            name.as_deref().unwrap_or(id),
                            base_url,
                        )
                    },
                )?;
                Ok(Arc::new(provider))
            }
            #[cfg(feature = "openai-compatible")]
            Factory::OpenAICompatible => Err(packages::unknown(id, provider_names)),
            #[cfg(feature = "preset")]
            Factory::Preset(descriptor, media) => {
                let Some(factory) = media else {
                    return Ok(Arc::new(crate::preset::create(id, settings)?));
                };
                let base = Arc::new(crate::preset::create(id, settings.clone())?);
                let provider = (factory.create)(descriptor, settings)?;
                Ok(Arc::new(crate::shared::media_overlay::MediaOverlay::new(
                    base,
                    provider,
                    factory.models,
                )))
            }
            #[cfg(not(feature = "preset"))]
            Factory::Media(descriptor, factory) => {
                aimux_provider_utils::catalog::preset::validate_params(
                    descriptor,
                    &settings.params,
                )?;
                (factory.create)(descriptor, settings)
            }
        }
    }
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
                (ModalityKind::ImageModel, |_| true),
                #[cfg(feature = "bytedance-video")]
                (ModalityKind::VideoModel, |_| true),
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
                (ModalityKind::ImageModel, |id| {
                    crate::minimax::IMAGE_MODEL_IDS.contains(&id)
                }),
                #[cfg(feature = "minimax-video")]
                (ModalityKind::VideoModel, |id| {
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

fn unsupported(name: &str, field: &str) -> AiMuxError {
    AiMuxError::invalid_argument(format!("provider '{name}' has no `{field}` setting"))
}

pub(crate) struct NativeFactory {
    create: fn(&str, PresetSettings, Option<String>) -> ProviderResult,
    pub(crate) modalities: &'static [ModalityKind],
}

pub(crate) fn native_factory(name: &str) -> Option<NativeFactory> {
    macro_rules! package {
        (@registry $(
            $id:literal [ $( $feature:literal $(=> $modality:ident)? ),+ $(,)? ] => $create:expr,
        )+) => {
            match name {
                $(
                    #[cfg(any($(feature = $feature),+))]
                    $id => Some(NativeFactory {
                        create: $create,
                        modalities: &[$($(
                            #[cfg(feature = $feature)]
                            ModalityKind::$modality,
                        )?)+],
                    }),
                )+
                _ => None,
            }
        };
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
        ($module:ident, $create:ident, $settings:ident,
            string_key $(+ $name:ident)? $(, $defaults:expr)?
        ) => {
            |id, settings, _name| {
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
                    $($name: _name,)?
                    base_url: settings.base_url,
                    headers: settings.headers,
                    fetch: settings.fetch,
                    $(..$defaults)?
                })?))
            }
        };
    }

    package! { @registry
        "amazon_bedrock" ["bedrock"] => |_, settings, _| {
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
        "anthropic" ["anthropic"] => package!(
            anthropic,
            create_anthropic,
            AnthropicProviderSettings,
            string_key,
            Default::default()
        ),
        "cohere" ["cohere"] => package!(
            cohere,
            create_cohere,
            CohereProviderSettings,
            string_key,
            Default::default()
        ),
        "deepseek" ["deepseek"] => package!(
            deepseek,
            create_deepseek,
            DeepSeekProviderSettings,
            string_key
        ),
        "google" ["google"] => package!(
            google,
            create_google,
            GoogleProviderSettings,
            string_key + name,
            Default::default()
        ),
        "groq" ["groq"] => package!(groq, create_groq, GroqProviderSettings, string_key),
        "mistral" ["mistral"] => package!(
            mistral,
            create_mistral,
            MistralProviderSettings,
            string_key,
            Default::default()
        ),
        "openai" ["openai"] => package!(
            openai,
            create_openai,
            OpenAIProviderSettings,
            string_key,
            Default::default()
        ),
        "xai" ["xai"] => package!(
            xai,
            create_xai,
            XAIProviderSettings,
            string_key,
            Default::default()
        ),
        "elevenlabs" [
            "elevenlabs-speech" => SpeechModel,
            "elevenlabs-transcription" => TranscriptionModel,
        ] => package!(
            elevenlabs,
            create_elevenlabs,
            ElevenLabsProviderSettings,
            transform,
            Default::default()
        ),
        "huggingface" ["huggingface"] => package!(
            huggingface,
            create_huggingface,
            HuggingFaceProviderSettings,
            transform
        ),
        "voyage" [
            "voyage-embedding" => EmbeddingModel,
            "voyage-reranking" => RerankingModel,
        ] => package!(voyage, create_voyage, VoyageProviderSettings, transform),
        "assemblyai" ["assemblyai"] => package!(assemblyai, create_assemblyai, AssemblyAIProviderSettings),
        "black_forest_labs" ["black-forest-labs"] => package!(
            black_forest_labs,
            create_black_forest_labs,
            BlackForestLabsProviderSettings
        ),
        "cartesia" [
            "cartesia-speech" => SpeechModel,
            "cartesia-transcription" => TranscriptionModel,
        ] => package!(cartesia, create_cartesia, CartesiaProviderSettings),
        "deepgram" ["deepgram"] => package!(deepgram, create_deepgram, DeepgramProviderSettings),
        "exa_ai" ["exa-ai"] => package!(exa_ai, create_exa_ai, ExaAiProviderSettings),
        "fal" [
            "fal-image" => ImageModel,
            "fal-video" => VideoModel,
            "fal-transcription" => TranscriptionModel,
        ] => package!(fal, create_fal, FalProviderSettings),
        "firecrawl" ["firecrawl"] => package!(firecrawl, create_firecrawl, FirecrawlProviderSettings),
        "gladia" ["gladia"] => package!(gladia, create_gladia, GladiaProviderSettings),
        "hume" ["hume"] => package!(hume, create_hume, HumeProviderSettings),
        "jina_ai" ["jina-ai"] => package!(jina_ai, create_jina_ai, JinaAiProviderSettings),
        "klingai" ["klingai"] => package!(klingai, create_klingai, KlingAIProviderSettings),
        "linkup" ["linkup"] => package!(linkup, create_linkup, LinkupProviderSettings),
        "lmnt" ["lmnt"] => package!(lmnt, create_lmnt, LMNTProviderSettings),
        "luma" ["luma"] => package!(luma, create_luma, LumaProviderSettings),
        "parallel_ai" [
            "parallel-ai-search" => SearchModel,
            "parallel-ai-decision" => Decision,
        ] => package!(parallel_ai, create_parallel_ai, ParallelAiProviderSettings),
        "prodia" [
            "prodia-image" => ImageModel,
            "prodia-video" => VideoModel,
        ] => package!(prodia, create_prodia, ProdiaProviderSettings),
        "recraft" ["recraft"] => package!(recraft, create_recraft, RecraftProviderSettings),
        "replicate" [
            "replicate-image" => ImageModel,
            "replicate-video" => VideoModel,
        ] => package!(replicate, create_replicate, ReplicateProviderSettings),
        "revai" ["revai"] => package!(revai, create_revai, RevaiProviderSettings),
        "runwayml" ["runwayml"] => package!(runwayml, create_runwayml, RunwaymlProviderSettings),
        "searxng" ["searxng"] => package!(searxng, create_searxng, SearxngProviderSettings),
        "serper" ["serper"] => package!(serper, create_serper, SerperProviderSettings),
        "stability" ["stability"] => package!(stability, create_stability, StabilityProviderSettings),
        "tavily" ["tavily"] => package!(tavily, create_tavily, TavilyProviderSettings),
        "tinyfish" ["tinyfish"] => package!(tinyfish, create_tinyfish, TinyfishProviderSettings),
        "you_com" ["you-com"] => package!(you_com, create_you_com, YouComProviderSettings),
        "jev" ["typesafe"] => |id, settings, _| {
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
        "typesafe" ["typesafe"] => |id, settings, _| {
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
        "azure" ["azure"] => |id, settings, _| {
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
        "google_pse" ["google-pse"] => |id, settings, _| {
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
        "aws_polly" ["aws-polly"] => |id, settings, _| {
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
        "dataforseo" ["dataforseo"] => |id, settings, _| {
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
        "google_vertex" ["vertex"] => |_, settings, _| {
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
        "anthropic_aws" ["anthropic-aws"] => |id, settings, _| {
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
        "codex" ["codex"] => |id, settings, _| {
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
    }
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
    packages::lookup(name).and_then(|package| package.descriptor.api_key_env.as_deref())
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
    packages::lookup(name).and_then(Package::default_base_url)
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
    packages::compiled_packages()
        .iter()
        .filter(|package| package.descriptor.supports_default_instance)
        .map(|package| {
            let name = package.id();
            let provider = package
                .create(PresetSettings::default(), None)
                .expect("a provider with a default instance must accept default settings");
            (name.to_owned(), provider)
        })
        .collect()
}

#[cfg(all(test, feature = "full"))]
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
        let without = crate::preset::entries()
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

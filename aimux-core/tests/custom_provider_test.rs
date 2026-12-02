//! Port of `ai/src/registry/custom-provider.test.ts`, plus the
//! `custom evaluation models` and `evaluation registry` cases of
//! `ai/src/registry/evaluation-model.test.ts` that apply here. Since
//! `ai@7.0.128` those lookups are `decisionModel`
//! (`src/registry/custom-provider.ts:241-258`,
//! `src/registry/provider-registry.ts:447-461`); aimux has the decision
//! lookup only.
//!
//! Not ported, with the reason:
//! - `should convert v2 and v3 ... to v4 on demand` and the v2/v3 fallback
//!   cases: there is one model-trait version, so nothing is converted.
//! - `string model ids` and `resolves string aliases through the configured
//!   default provider`: Rust has no global default provider, so an alias
//!   table holds models only.
//! - The Gateway, `evaluate()` and spec-version cases of
//!   `evaluation-model.test.ts`: `evaluate()` and version checks are not part
//!   of this port.
//! - The inherited-property alias names (`toString`, `constructor`,
//!   `__proto__`) are kept in the `reports missing alias` loop although a
//!   Rust map has no inherited keys.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::future::BoxFuture;

use aimux_core::provider_registry::{ProviderRegistryOptions, create_provider_registry};
use aimux_core::wrap_provider::wrap_provider;
use aimux_core::{CustomProviderOptions, custom_provider};
use aimux_provider::decision_model::{
    DecisionCallOptions, DecisionModel, DecisionQuestionType, DecisionResult,
};
use aimux_provider::embedding_model::{EmbeddingCallOptions, EmbeddingModel, EmbeddingResult};
use aimux_provider::error::AiMuxError;
use aimux_provider::files_model::{Files, UploadFileCallOptions, UploadFileResult};
use aimux_provider::image_model::{ImageCallOptions, ImageModel, ImageResult};
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider::options::CallOptions;
use aimux_provider::provider::RuntimeModel;
use aimux_provider::provider::{Provider, ProviderDiscovery};
use aimux_provider::reranking_model::{RerankingCallOptions, RerankingModel, RerankingResult};
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::search_model::{SearchCallOptions, SearchModel, SearchResult};
use aimux_provider::skills_model::{Skills, UploadSkillCallOptions, UploadSkillResult};
use aimux_provider::speech_model::{SpeechCallOptions, SpeechModel, SpeechResult};
use aimux_provider::transcription_model::{
    TranscriptionCallOptions, TranscriptionModel, TranscriptionResult,
};
use aimux_provider::video_model::{
    VideoCallOptions, VideoModel, VideoOperationStart, VideoOperationStatus,
};

/// A stub whose only identity is the id it was created with; none of its
/// operations is ever called.
macro_rules! stub {
    ($name:ident: $trait:ident { $($item:item)* }) => {
        struct $name(&'static str);
        #[async_trait]
        impl $trait for $name {
            fn provider(&self) -> &str {
                "mock-provider"
            }
            fn model_id(&self) -> &str {
                self.0
            }
            $($item)*
        }
    };
}

stub!(MockLanguage: LanguageModel {
    async fn do_generate(&self, _: &CallOptions) -> Result<GenerateResult, AiMuxError> { unreachable!() }
    async fn do_stream(&self, _: &CallOptions) -> Result<StreamResult, AiMuxError> { unreachable!() }
});
stub!(MockEmbedding: EmbeddingModel {
    fn max_embeddings_per_call(&self) -> Option<u32> { None }
    fn supports_parallel_calls(&self) -> bool { false }
    async fn do_embed(&self, _: &EmbeddingCallOptions) -> Result<EmbeddingResult, AiMuxError> { unreachable!() }
});
stub!(MockImage: ImageModel {
    fn max_images_per_call(&self) -> Option<u32> { None }
    async fn do_generate(&self, _: &ImageCallOptions) -> Result<ImageResult, AiMuxError> { unreachable!() }
});
stub!(MockTranscription: TranscriptionModel {
    async fn do_generate(&self, _: &TranscriptionCallOptions) -> Result<TranscriptionResult, AiMuxError> { unreachable!() }
});
stub!(MockSpeech: SpeechModel {
    async fn do_generate(&self, _: &SpeechCallOptions) -> Result<SpeechResult, AiMuxError> { unreachable!() }
});
stub!(MockReranking: RerankingModel {
    async fn do_rerank(&self, _: &RerankingCallOptions) -> Result<RerankingResult, AiMuxError> { unreachable!() }
});
stub!(MockVideo: VideoModel {
    fn max_videos_per_call(&self) -> Option<u32> { None }
    async fn do_start(&self, _: &VideoCallOptions) -> Result<VideoOperationStart, AiMuxError> { unreachable!() }
    async fn do_status(&self, _: &serde_json::Value, _: &VideoCallOptions) -> Result<VideoOperationStatus, AiMuxError> { unreachable!() }
});
stub!(MockSearch: SearchModel {
    async fn do_search(&self, _: &SearchCallOptions) -> Result<SearchResult, AiMuxError> { unreachable!() }
});
stub!(MockDecision: DecisionModel {
    fn supported_question_types(&self) -> &[DecisionQuestionType] { &[] }
    async fn do_decide(&self, _: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> { unreachable!() }
});

struct MockFiles;
#[async_trait]
impl Files for MockFiles {
    fn provider(&self) -> &str {
        "mock-provider"
    }
    async fn upload_file(&self, _: &UploadFileCallOptions) -> Result<UploadFileResult, AiMuxError> {
        unreachable!()
    }
}

struct MockDiscovery(&'static str);
impl ProviderDiscovery for MockDiscovery {
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<RuntimeModel>, AiMuxError>> {
        Box::pin(async move {
            Ok(vec![RuntimeModel {
                id: self.0.to_owned(),
                owned_by: None,
                created: None,
                limits: None,
            }])
        })
    }
}

/// The fallback's discovery interface; a promoted constant, so `Fallback` can
/// lend it.
const FALLBACK_DISCOVERY: &MockDiscovery = &MockDiscovery("fallback-listed");

struct MockSkills;
#[async_trait]
impl Skills for MockSkills {
    fn provider(&self) -> &str {
        "mock-provider"
    }
    async fn upload_skill(
        &self,
        _: &UploadSkillCallOptions,
    ) -> Result<UploadSkillResult, AiMuxError> {
        unreachable!()
    }
}

/// A provider that serves a `"fallback"` model for every modality and records
/// each lookup as `"{method}:{id}"`; `decision`, `files`, `skills` and
/// `discovery` choose whether it offers those at all.
#[derive(Default)]
struct Fallback {
    calls: Mutex<Vec<String>>,
    decision: bool,
    files: bool,
    skills: bool,
    discovery: bool,
}

impl Fallback {
    fn record(&self, method: &str, id: &str) {
        self.calls.lock().unwrap().push(format!("{method}:{id}"));
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Provider for Fallback {
    fn language_model(&self, id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        self.record("language_model", id);
        Ok(Arc::new(MockLanguage("fallback")))
    }
    fn embedding_model(&self, id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        self.record("embedding_model", id);
        Ok(Arc::new(MockEmbedding("fallback")))
    }
    fn image_model(&self, id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        self.record("image_model", id);
        Ok(Arc::new(MockImage("fallback")))
    }
    fn transcription_model(
        &self,
        id: &str,
    ) -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>> {
        self.record("transcription_model", id);
        Some(Ok(Arc::new(MockTranscription("fallback"))))
    }
    fn speech_model(&self, id: &str) -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>> {
        self.record("speech_model", id);
        Some(Ok(Arc::new(MockSpeech("fallback"))))
    }
    fn reranking_model(&self, id: &str) -> Option<Result<Arc<dyn RerankingModel>, AiMuxError>> {
        self.record("reranking_model", id);
        Some(Ok(Arc::new(MockReranking("fallback"))))
    }
    fn video_model(&self, id: &str) -> Option<Result<Arc<dyn VideoModel>, AiMuxError>> {
        self.record("video_model", id);
        Some(Ok(Arc::new(MockVideo("fallback"))))
    }
    fn search_model(&self, id: &str) -> Option<Result<Arc<dyn SearchModel>, AiMuxError>> {
        self.record("search_model", id);
        Some(Ok(Arc::new(MockSearch("fallback"))))
    }
    fn decision_model(&self, id: &str) -> Option<Result<Arc<dyn DecisionModel>, AiMuxError>> {
        self.record("decision_model", id);
        self.decision
            .then(|| Ok(Arc::new(MockDecision("fallback")) as _))
    }
    fn language_model_with_api(
        &self,
        api: aimux_provider::LanguageApi,
        id: &str,
    ) -> Option<Result<Arc<dyn LanguageModel>, AiMuxError>> {
        self.record("language_model_with_api", id);
        (api == aimux_provider::LanguageApi::Chat)
            .then(|| Ok(Arc::new(MockLanguage("fallback")) as _))
    }
    fn files(&self) -> Option<Arc<dyn Files>> {
        self.record("files", "");
        self.files.then(|| Arc::new(MockFiles) as _)
    }
    fn skills(&self) -> Option<Arc<dyn Skills>> {
        self.record("skills", "");
        self.skills.then(|| Arc::new(MockSkills) as _)
    }
    fn discovery(&self) -> Option<&dyn ProviderDiscovery> {
        self.record("discovery", "");
        self.discovery
            .then_some(FALLBACK_DISCOVERY as &dyn ProviderDiscovery)
    }
}

fn assert_no_such_model(result: Result<impl Sized, AiMuxError>, id: &str, model_type: &str) {
    match result {
        Err(AiMuxError::NoSuchModel {
            model_id,
            model_type: t,
        }) => {
            assert_eq!((model_id.as_str(), t.as_str()), (id, model_type));
        }
        Err(other) => panic!("expected NoSuchModel, got {other:?}"),
        Ok(_) => panic!("expected NoSuchModel, got a model"),
    }
}

/// The three cases every modality has: the aliased model, the fallback, and
/// `NoSuchModel` without either. `$get` looks `"test-model"` up on a provider.
macro_rules! modality_cases {
    ($group:ident, $mock:ident, $field:ident, $model_type:literal, $get:expr) => {
        mod $group {
            use super::*;

            /// TS: should return the model if it exists
            #[test]
            fn returns_the_aliased_model() {
                let provider = custom_provider(CustomProviderOptions {
                    $field: HashMap::from([(
                        "test-model".to_string(),
                        Arc::new($mock("table")) as _,
                    )]),
                    ..Default::default()
                });
                assert_eq!(($get)(&provider).unwrap().model_id(), "table");
            }

            /// TS: should use fallback provider if model not found and fallback exists
            #[test]
            fn uses_the_fallback_provider() {
                let fallback = Arc::new(Fallback {
                    decision: true,
                    ..Default::default()
                });
                let provider = custom_provider(CustomProviderOptions {
                    fallback_provider: Some(fallback.clone()),
                    ..Default::default()
                });
                assert_eq!(($get)(&provider).unwrap().model_id(), "fallback");
                assert_eq!(fallback.calls().len(), 1);
                assert!(fallback.calls()[0].ends_with(":test-model"));
            }

            /// TS: should throw NoSuchModelError if model not found and no fallback
            #[test]
            fn reports_no_such_model_without_a_fallback() {
                let provider = custom_provider(CustomProviderOptions::default());
                assert_no_such_model(($get)(&provider), "test-model", $model_type);
            }
        }
    };
}

modality_cases!(
    language_model,
    MockLanguage,
    language_models,
    "languageModel",
    |p: &aimux_core::CustomProvider| p.language_model("test-model")
);
modality_cases!(
    embedding_model,
    MockEmbedding,
    embedding_models,
    "embeddingModel",
    |p: &aimux_core::CustomProvider| p.embedding_model("test-model")
);
modality_cases!(
    image_model,
    MockImage,
    image_models,
    "imageModel",
    |p: &aimux_core::CustomProvider| p.image_model("test-model")
);
modality_cases!(
    transcription_model,
    MockTranscription,
    transcription_models,
    "transcriptionModel",
    |p: &aimux_core::CustomProvider| p.transcription_model("test-model").unwrap()
);
modality_cases!(
    speech_model,
    MockSpeech,
    speech_models,
    "speechModel",
    |p: &aimux_core::CustomProvider| p.speech_model("test-model").unwrap()
);
modality_cases!(
    reranking_model,
    MockReranking,
    reranking_models,
    "rerankingModel",
    |p: &aimux_core::CustomProvider| p.reranking_model("test-model").unwrap()
);
modality_cases!(
    video_model,
    MockVideo,
    video_models,
    "videoModel",
    |p: &aimux_core::CustomProvider| p.video_model("test-model").unwrap()
);
modality_cases!(
    search_model,
    MockSearch,
    search_models,
    "searchModel",
    |p: &aimux_core::CustomProvider| p.search_model("test-model").unwrap()
);
modality_cases!(
    decision_model,
    MockDecision,
    decision_models,
    "decisionModel",
    |p: &aimux_core::CustomProvider| p.decision_model("test-model").unwrap()
);

/// TS: should return the files interface if it exists
#[test]
fn returns_the_files_interface() {
    let provider = custom_provider(CustomProviderOptions {
        files: Some(Arc::new(MockFiles)),
        ..Default::default()
    });
    assert!(provider.files().is_some());
}

/// TS: should use fallback provider files if files is not configured and fallback exists
#[test]
fn uses_fallback_provider_files() {
    let fallback = Arc::new(Fallback {
        files: true,
        ..Default::default()
    });
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(fallback.clone()),
        ..Default::default()
    });
    assert!(provider.files().is_some());
    assert_eq!(fallback.calls(), ["files:"]);
}

/// TS: should not expose files if files is not configured and fallback does not support files
#[test]
fn does_not_expose_files_without_configuration_or_fallback_support() {
    assert!(
        custom_provider(CustomProviderOptions::default())
            .files()
            .is_none()
    );
    let fallback = Arc::new(Fallback::default());
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(fallback),
        ..Default::default()
    });
    assert!(provider.files().is_none());
}

/// TS: should return the skills interface if it exists
#[test]
fn returns_the_skills_interface() {
    let provider = custom_provider(CustomProviderOptions {
        skills: Some(Arc::new(MockSkills)),
        ..Default::default()
    });
    assert!(provider.skills().is_some());
}

/// TS: should use fallback provider skills if skills is not configured and fallback exists
#[test]
fn uses_fallback_provider_skills() {
    let fallback = Arc::new(Fallback {
        skills: true,
        ..Default::default()
    });
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(fallback.clone()),
        ..Default::default()
    });
    assert!(provider.skills().is_some());
    assert_eq!(fallback.calls(), ["skills:"]);
}

/// TS: should not expose skills if skills is not configured and fallback does not support skills
#[test]
fn does_not_expose_skills_without_configuration_or_fallback_support() {
    assert!(
        custom_provider(CustomProviderOptions::default())
            .skills()
            .is_none()
    );
    let fallback = Arc::new(Fallback::default());
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(fallback),
        ..Default::default()
    });
    assert!(provider.skills().is_none());
}

// Discovery is an aimux extension with no upstream counterpart; it follows
// upstream's files/skills forwarding (`ai@7.0.127
// src/registry/custom-provider.ts:268-283`: `files ?? fallbackProvider.files()`).

async fn listed(provider: &aimux_core::CustomProvider) -> Option<Vec<String>> {
    let discovery = provider.discovery()?;
    let models = discovery.list_models().await.unwrap();
    Some(models.into_iter().map(|m| m.id).collect())
}

/// Mirrors TS: should return the files interface if it exists
#[tokio::test]
async fn returns_the_discovery_interface() {
    let fallback = Arc::new(Fallback {
        discovery: true,
        ..Default::default()
    });
    let provider = custom_provider(CustomProviderOptions {
        discovery: Some(Arc::new(MockDiscovery("configured"))),
        fallback_provider: Some(fallback.clone()),
        ..Default::default()
    });
    assert_eq!(listed(&provider).await, Some(vec!["configured".to_owned()]));
    assert!(fallback.calls().is_empty());
}

/// Mirrors TS: should use fallback provider files if files is not configured and fallback exists
#[tokio::test]
async fn uses_fallback_provider_discovery() {
    let fallback = Arc::new(Fallback {
        discovery: true,
        ..Default::default()
    });
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(fallback.clone()),
        ..Default::default()
    });
    assert_eq!(
        listed(&provider).await,
        Some(vec!["fallback-listed".to_owned()])
    );
    assert_eq!(fallback.calls(), ["discovery:"]);
}

/// Mirrors TS: should not expose files if files is not configured and fallback does not support files
#[test]
fn does_not_expose_discovery_without_configuration_or_fallback_support() {
    assert!(
        custom_provider(CustomProviderOptions::default())
            .discovery()
            .is_none()
    );
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(Arc::new(Fallback::default())),
        ..Default::default()
    });
    assert!(provider.discovery().is_none());
}

// ── evaluation-model.test.ts (decision lookups) ─────────────────────────────

/// TS: resolves an alias before consulting the fallback
#[test]
fn decision_alias_wins_over_the_fallback() {
    let fallback = Arc::new(Fallback {
        decision: true,
        ..Default::default()
    });
    let provider = custom_provider(CustomProviderOptions {
        decision_models: HashMap::from([(
            "alias".to_string(),
            Arc::new(MockDecision("table")) as _,
        )]),
        fallback_provider: Some(fallback.clone()),
        ..Default::default()
    });
    assert_eq!(
        provider
            .decision_model("alias")
            .unwrap()
            .unwrap()
            .model_id(),
        "table"
    );
    assert!(fallback.calls().is_empty());
}

/// TS: preserves the fallback receiver
#[test]
fn decision_fallback_serves_ids_missing_from_the_table() {
    let fallback = Arc::new(Fallback {
        decision: true,
        ..Default::default()
    });
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(fallback.clone()),
        ..Default::default()
    });
    assert_eq!(
        provider
            .decision_model("model:version")
            .unwrap()
            .unwrap()
            .model_id(),
        "fallback"
    );
    assert_eq!(fallback.calls(), ["decision_model:model:version"]);
}

/// TS: reports missing alias %s without treating inherited properties as models
#[test]
fn decision_reports_missing_aliases() {
    let provider = custom_provider(CustomProviderOptions {
        decision_models: HashMap::from([(
            "known".to_string(),
            Arc::new(MockDecision("table")) as _,
        )]),
        ..Default::default()
    });
    for id in ["missing", "toString", "constructor", "__proto__"] {
        assert_no_such_model(provider.decision_model(id).unwrap(), id, "decisionModel");
    }
}

/// TS: reports an unavailable fallback model
#[test]
fn decision_reports_an_unavailable_fallback_model() {
    let provider = custom_provider(CustomProviderOptions {
        fallback_provider: Some(Arc::new(Fallback::default())),
        ..Default::default()
    });
    assert_no_such_model(
        provider.decision_model("missing").unwrap(),
        "missing",
        "decisionModel",
    );
}

fn registry(
    providers: Vec<(&str, Arc<dyn Provider>)>,
    separator: &str,
) -> aimux_core::ProviderRegistry {
    create_provider_registry(
        providers
            .into_iter()
            .map(|(id, p)| (id.to_string(), p))
            .collect::<BTreeMap<_, _>>(),
        ProviderRegistryOptions {
            separator: separator.to_string(),
            ..Default::default()
        },
    )
}

/// TS: preserves model identity, receiver, and colons inside model IDs
#[test]
fn registry_keeps_colons_inside_model_ids() {
    let provider = Arc::new(Fallback {
        decision: true,
        ..Default::default()
    });
    let registry = registry(vec![("provider", provider.clone())], ":");
    let model = registry.decision_model("provider:model:version").unwrap();
    assert_eq!(model.model_id(), "fallback");
    assert_eq!(provider.calls(), ["decision_model:model:version"]);
}

/// TS: preserves legacy provider extensions and custom separators
#[test]
fn registry_honors_a_custom_separator() {
    let provider = Arc::new(Fallback {
        decision: true,
        ..Default::default()
    });
    let registry = registry(vec![("provider", provider.clone())], "::");
    registry.decision_model("provider::model::version").unwrap();
    assert_eq!(provider.calls(), ["decision_model:model::version"]);
}

/// TS: identifies unknown providers with the existing marker-based error
#[test]
fn registry_identifies_unknown_providers() {
    let registry = registry(vec![("known", Arc::new(Fallback::default()))], ":");
    match registry.decision_model("missing:model") {
        Err(AiMuxError::NoSuchProvider {
            provider_id,
            model_type,
            available_providers,
            ..
        }) => {
            assert_eq!(provider_id, "missing");
            assert_eq!(model_type, "decisionModel");
            assert_eq!(available_providers, ["known"]);
        }
        other => panic!("expected NoSuchProvider, got {:?}", other.err()),
    }
}

/// TS: reports malformed IDs
#[test]
fn registry_reports_malformed_ids() {
    assert_no_such_model(
        registry(vec![], ":").decision_model("model"),
        "model",
        "decisionModel",
    );
}

/// TS: reports missing evaluation capabilities or models
#[test]
fn registry_reports_missing_decision_models() {
    // A provider that offers no decision models at all, and one that
    // declines this id, are the same to the registry.
    let registry = registry(vec![("provider", Arc::new(Fallback::default()))], ":");
    assert_no_such_model(
        registry.decision_model("provider:model"),
        "provider:model",
        "decisionModel",
    );
}

struct OverrideProviderName(&'static str);

impl LanguageModelMiddleware for OverrideProviderName {
    fn override_provider(&self, _: &dyn LanguageModel) -> Option<String> {
        Some(self.0.to_string())
    }
}

#[test]
fn custom_provider_explicit_language_apis_do_not_fall_back_to_fallback_provider() {
    use aimux_provider::LanguageApi;

    let fallback = Arc::new(Fallback::default());
    // Also lock in exhaustive construction of `CustomProviderOptions` without
    // `..Default::default()` so no breaking pub fields are added.
    let custom = custom_provider(CustomProviderOptions {
        language_models: HashMap::new(),
        embedding_models: HashMap::new(),
        image_models: HashMap::new(),
        transcription_models: HashMap::new(),
        speech_models: HashMap::new(),
        reranking_models: HashMap::new(),
        video_models: HashMap::new(),
        search_models: HashMap::new(),
        decision_models: HashMap::new(),
        files: None,
        skills: None,
        discovery: None,
        fallback_provider: Some(fallback.clone()),
    })
    .with_language_api_models(
        LanguageApi::Chat,
        HashMap::from([(
            "m1".to_string(),
            Arc::new(MockLanguage("explicit-chat")) as Arc<dyn LanguageModel>,
        )]),
    );
    let hit = custom
        .language_model_with_api(LanguageApi::Chat, "m1")
        .expect("registered chat api")
        .unwrap();
    assert_eq!(hit.model_id(), "explicit-chat");
    assert!(
        custom
            .language_model_with_api(LanguageApi::Responses, "m1")
            .is_none()
    );
    assert!(
        custom
            .language_model_with_api(LanguageApi::Completion, "m1")
            .is_none()
    );
    assert!(
        custom
            .language_model_with_api(LanguageApi::Messages, "m1")
            .is_none()
    );
    let miss = custom
        .language_model_with_api(LanguageApi::Chat, "missing")
        .expect("registered api rejects missing id");
    assert_no_such_model(miss, "missing", "chat");
    assert!(fallback.calls().is_empty());

    let empty_noop = custom_provider(CustomProviderOptions::default())
        .with_language_api_models(LanguageApi::Chat, HashMap::new())
        .with_language_api_model(
            LanguageApi::Responses,
            "r1",
            Arc::new(MockLanguage("explicit-responses")),
        );
    assert!(
        empty_noop
            .language_model_with_api(LanguageApi::Chat, "m1")
            .is_none()
    );
    assert_eq!(
        empty_noop
            .language_model_with_api(LanguageApi::Responses, "r1")
            .unwrap()
            .unwrap()
            .model_id(),
        "explicit-responses"
    );
}

#[test]
fn wrap_provider_wraps_language_api_models_and_preserves_none() {
    use aimux_provider::LanguageApi;

    let inner = Arc::new(Fallback::default());
    let wrapped = wrap_provider(
        inner,
        &[Arc::new(OverrideProviderName("wrapped.provider"))],
        &[],
    );
    let model = wrapped
        .language_model_with_api(LanguageApi::Chat, "m1")
        .expect("chat supported")
        .unwrap();
    assert_eq!(model.provider(), "wrapped.provider");
    assert!(
        wrapped
            .language_model_with_api(LanguageApi::Responses, "m1")
            .is_none()
    );
}

#[test]
fn registry_supports_dynamic_mutations_derived_clones_and_language_apis() {
    use aimux_provider::LanguageApi;

    let base = create_provider_registry(
        BTreeMap::from([(
            "alpha".to_string(),
            Arc::new(Fallback::default()) as Arc<dyn Provider>,
        )]),
        ProviderRegistryOptions {
            separator: ":".to_string(),
            language_model_middleware: vec![Arc::new(OverrideProviderName("reg.wrapped"))],
            image_model_middleware: Vec::new(),
        },
    );
    assert_eq!(base.separator(), ":");
    assert!(base.contains_provider("alpha"));
    assert_eq!(base.len(), 1);
    assert!(!base.is_empty());
    assert_eq!(base.provider_ids(), vec!["alpha".to_string()]);
    assert_eq!(
        base.provider("alpha").unwrap().specification_version(),
        "v4"
    );
    assert_eq!(
        base.language_model("alpha:gpt")
            .unwrap()
            .specification_version(),
        "v4"
    );

    let chat_model = base
        .language_model_with_api(LanguageApi::Chat, "alpha:gpt")
        .unwrap();
    assert_eq!(chat_model.provider(), "reg.wrapped");
    assert!(
        base.language_model_with_api(LanguageApi::Responses, "alpha:gpt")
            .is_err()
    );

    let derived = base.with_provider("beta", Arc::new(Fallback::default()));
    assert!(!base.contains_provider("beta"));
    assert_eq!(
        derived.provider_ids(),
        vec!["alpha".to_string(), "beta".to_string()]
    );
    let derived_removed = derived.without_provider("alpha");
    assert_eq!(derived_removed.provider_ids(), vec!["beta".to_string()]);
    assert!(derived.contains_provider("alpha"));

    let derived_multi = base.with_providers([
        (
            "gamma".to_string(),
            Arc::new(Fallback::default()) as Arc<dyn Provider>,
        ),
        (
            "delta".to_string(),
            Arc::new(Fallback::default()) as Arc<dyn Provider>,
        ),
    ]);
    assert_eq!(
        derived_multi.provider_ids(),
        vec![
            "alpha".to_string(),
            "delta".to_string(),
            "gamma".to_string()
        ]
    );

    assert!(
        base.register("dyn", Arc::new(Fallback::default()))
            .is_none()
    );
    assert!(base.contains_provider("dyn"));
    base.extend_providers([(
        "dyn2".to_string(),
        Arc::new(Fallback::default()) as Arc<dyn Provider>,
    )]);
    assert_eq!(base.len(), 3);
    assert!(base.unregister("dyn").is_some());
    assert!(!base.contains_provider("dyn"));

    base.replace_providers(BTreeMap::from([(
        "only".to_string(),
        Arc::new(Fallback::default()) as Arc<dyn Provider>,
    )]));
    assert_eq!(base.provider_ids(), vec!["only".to_string()]);
}

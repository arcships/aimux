use std::sync::Arc;

use aimux_provider::{AiMuxError, Provider};
use aimux_provider_utils::{
    FetchFunction, ModalityKind, PackageDescriptor, PackageKind, ProcessDefaultFetch, StringOrEnv,
    catalog,
};
use aimux_providers::{
    ProviderConfigSettings, ProviderEntrySpec, catalogue::normalize_provider_name,
    create_offline_provider, create_provider, exchange_policy, is_known_provider,
    is_offline_provider_supported, offline_provider_names, package_descriptor, package_descriptors,
    package_ids, provider_from_config, provider_names,
};

fn dummy_fetch() -> FetchFunction {
    Arc::new(ProcessDefaultFetch)
}

fn construct_enabled_provider(
    id: &str,
    descriptor: &PackageDescriptor,
) -> Result<Arc<dyn Provider>, AiMuxError> {
    if is_offline_provider_supported(id) {
        return create_offline_provider(id, dummy_fetch());
    }
    let has = |field: &str| descriptor.settings.iter().any(|s| s.name == field);
    let mut settings = ProviderConfigSettings::default();
    if has("baseUrl") {
        settings.base_url = Some("https://api.example.test/v1".to_owned());
    }
    if has("endpoint") {
        settings.endpoint = Some("https://api.example.test/v1".to_owned());
    }
    if has("apiKey") {
        settings.api_key = Some(StringOrEnv::Literal("test-key".to_owned()));
    } else if has("accessKeyId") && has("secretAccessKey") {
        settings.access_key_id = Some(StringOrEnv::Literal("test-akid".to_owned()));
        settings.secret_access_key = Some(StringOrEnv::Literal("test-secret".to_owned()));
    }
    if has("region") {
        settings.region = Some("us-east-1".to_owned());
    }
    if has("project") {
        settings.project = Some("test-project".to_owned());
    }
    if has("location") {
        settings.location = Some("us-central1".to_owned());
    }
    if has("login") {
        settings.login = Some(StringOrEnv::Literal("test-login".to_owned()));
    }
    if has("password") {
        settings.password = Some(StringOrEnv::Literal("test-password".to_owned()));
    }
    if has("cx") {
        settings.cx = Some("test-cx".to_owned());
    }
    if has("params") {
        for param in &descriptor.template_params {
            settings
                .params
                .insert(param.name.clone(), "test-param".to_owned());
        }
    }
    provider_from_config(&ProviderEntrySpec {
        package: id.to_owned(),
        settings,
    })
}

fn assert_modality_contract(id: &str, provider: &dyn Provider, descriptor: &PackageDescriptor) {
    let modalities = &descriptor.modalities;
    if modalities.contains(&ModalityKind::LanguageModel) {
        assert!(
            provider.language_model("test-model").is_ok(),
            "{id}: expected LanguageModel for advertised modality"
        );
    } else {
        assert!(
            matches!(
                provider.language_model("test-model"),
                Err(AiMuxError::NoSuchModel { .. })
            ),
            "{id}: expected NoSuchModel for unadvertised LanguageModel"
        );
    }
    if modalities.contains(&ModalityKind::EmbeddingModel) {
        assert!(
            provider.embedding_model("test-model").is_ok(),
            "{id}: expected EmbeddingModel for advertised modality"
        );
    } else {
        assert!(
            matches!(
                provider.embedding_model("test-model"),
                Err(AiMuxError::NoSuchModel { .. })
            ),
            "{id}: expected NoSuchModel for unadvertised EmbeddingModel"
        );
    }
    if modalities.contains(&ModalityKind::ImageModel) {
        if id != "codex" {
            assert!(
                provider.image_model("test-model").is_ok(),
                "{id}: expected ImageModel for advertised modality"
            );
        }
    } else {
        assert!(
            matches!(
                provider.image_model("test-model"),
                Err(AiMuxError::NoSuchModel { .. })
            ),
            "{id}: expected NoSuchModel for unadvertised ImageModel"
        );
    }
    assert_eq!(
        provider.speech_model("test-model").is_some(),
        modalities.contains(&ModalityKind::SpeechModel),
        "{id}: SpeechModel availability mismatch"
    );
    assert_eq!(
        provider.transcription_model("test-model").is_some(),
        modalities.contains(&ModalityKind::TranscriptionModel),
        "{id}: TranscriptionModel availability mismatch"
    );
    let has_openai_compatible_video =
        descriptor.kind == PackageKind::Preset || id == "openai_compatible";
    assert_eq!(
        provider.video_model("test-model").is_some(),
        has_openai_compatible_video || modalities.contains(&ModalityKind::VideoModel),
        "{id}: VideoModel availability mismatch"
    );
    assert_eq!(
        provider.reranking_model("test-model").is_some(),
        modalities.contains(&ModalityKind::RerankingModel),
        "{id}: RerankingModel availability mismatch"
    );
    assert_eq!(
        provider.search_model("test-model").is_some(),
        modalities.contains(&ModalityKind::SearchModel),
        "{id}: SearchModel availability mismatch"
    );
    assert_eq!(
        provider.decision_model("test-model").is_some(),
        modalities.contains(&ModalityKind::Decision),
        "{id}: Decision availability mismatch"
    );
}

#[test]
fn known_vs_available_and_redaction_parity() -> Result<(), AiMuxError> {
    assert!(
        exchange_policy("elevenlabs.speech")
            .authentication_headers
            .contains(&"xi-api-key")
    );
    assert!(
        exchange_policy("google.generative-ai")
            .authentication_headers
            .contains(&"x-goog-api-key")
    );
    assert!(
        exchange_policy("google.generative-ai")
            .authentication_query
            .contains(&"key")
    );
    assert!(
        exchange_policy("anthropic.messages")
            .authentication_headers
            .contains(&"x-api-key")
    );
    assert!(
        exchange_policy("azure.chat")
            .authentication_headers
            .contains(&"api-key")
    );
    assert!(
        exchange_policy("hume.speech")
            .authentication_headers
            .contains(&"x-hume-api-key")
    );
    assert!(
        exchange_policy("prodia.image")
            .authentication_headers
            .contains(&"x-prodia-key")
    );

    let enabled = package_ids();
    let descriptors = package_descriptors();
    let descriptor_ids: Vec<&str> = descriptors.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(descriptor_ids, enabled);

    let offline_names = offline_provider_names();
    for id in &offline_names {
        assert!(
            enabled.contains(id),
            "offline provider {id} not in package_ids"
        );
    }

    for (index, id) in catalog::package_ids().into_iter().enumerate() {
        let _ = index;
        assert!(is_known_provider(id), "{id} must stay statically known");
        assert_eq!(
            exchange_policy(id).authentication_headers,
            catalog::exchange_policy::exchange_policy(id).authentication_headers,
            "{id}: static redaction headers must not depend on enabled features"
        );
        assert_eq!(
            exchange_policy(id).authentication_query,
            catalog::exchange_policy::exchange_policy(id).authentication_query,
            "{id}: static redaction query params must not depend on enabled features"
        );

        let normalized = normalize_provider_name(id);
        if enabled.contains(&id) {
            let singular = package_descriptor(id)
                .unwrap_or_else(|| panic!("missing singular package_descriptor for {id}"));
            let listed = descriptors
                .iter()
                .find(|d| d.id == id)
                .unwrap_or_else(|| panic!("missing list package_descriptors entry for {id}"));
            assert_eq!(
                &singular, listed,
                "{id}: singular vs list descriptor mismatch"
            );
            assert_eq!(normalized, catalog::provider_name_exact(id), "{id}");
            assert_eq!(
                is_offline_provider_supported(id),
                offline_names.contains(&id),
                "{id}: offline support mismatch"
            );
            if id != "openai_compatible" {
                assert!(
                    provider_names().contains(&id),
                    "{id}: enabled non-openai_compatible package missing from provider_names()"
                );
            }
            let provider = construct_enabled_provider(id, &singular)?;
            assert_modality_contract(id, provider.as_ref(), &singular);
            continue;
        }

        assert_eq!(package_descriptor(id), None, "{id}");
        assert_eq!(normalized, None, "{id}");
        assert!(!is_offline_provider_supported(id), "{id}");

        let feature = catalog::lookup_package_feature(id).unwrap();
        let expected_hint = format!("feature '{feature}' on aimux-providers");

        for result in [
            create_provider(id, Default::default()),
            create_offline_provider(id, dummy_fetch()),
            provider_from_config(&ProviderEntrySpec {
                package: id.to_owned(),
                settings: Default::default(),
            }),
        ] {
            let Err(AiMuxError::UnsupportedFunctionality(message)) = result else {
                panic!("expected UnsupportedFunctionality for disabled package {id}");
            };
            assert!(message.contains(&expected_hint), "{id}: {message}");
        }
    }

    for unknown in [
        create_provider("definitely_not_a_provider", Default::default()),
        create_offline_provider("definitely_not_a_provider", dummy_fetch()),
        provider_from_config(&ProviderEntrySpec {
            package: "definitely_not_a_provider".to_owned(),
            settings: Default::default(),
        }),
    ] {
        assert!(matches!(unknown, Err(AiMuxError::NoSuchProvider { .. })));
    }

    #[cfg(feature = "openai")]
    {
        let openai = create_provider("openai", Default::default())?;
        assert_eq!(
            openai.language_model("gpt-4o-mini")?.provider(),
            "openai.responses"
        );
    }
    #[cfg(feature = "deepgram")]
    {
        let deepgram = create_provider("deepgram", Default::default())?;
        assert_eq!(
            deepgram.transcription_model("nova-3").unwrap()?.provider(),
            "deepgram.transcription"
        );
    }
    #[cfg(feature = "tavily")]
    {
        let tavily = create_provider("tavily", Default::default())?;
        assert_eq!(
            tavily.search_model("tavily").unwrap()?.provider(),
            "tavily.search"
        );
    }

    #[cfg(all(
        feature = "elevenlabs-speech",
        not(feature = "elevenlabs-transcription")
    ))]
    {
        let desc = package_descriptor("elevenlabs").expect("elevenlabs OR-of-leaves enabled");
        assert_eq!(desc.modalities, vec![ModalityKind::SpeechModel]);
        let provider = create_provider("elevenlabs", Default::default())?;
        assert!(
            provider
                .speech_model("eleven_multilingual_v2")
                .unwrap()
                .is_ok()
        );
        assert!(provider.transcription_model("scribe_v1").is_none());
    }

    #[cfg(all(
        feature = "minimax-video",
        not(feature = "minimax-image"),
        not(feature = "preset")
    ))]
    {
        let desc = package_descriptor("minimax").expect("minimax native video enabled");
        assert_eq!(desc.kind, PackageKind::Native);
        assert_eq!(desc.modalities, vec![ModalityKind::VideoModel]);
        let provider = create_provider("minimax", Default::default())?;
        assert!(provider.video_model("MiniMax-H3").unwrap().is_ok());
        assert!(matches!(
            provider.language_model("MiniMax-M2"),
            Err(AiMuxError::NoSuchModel { .. })
        ));
        assert!(matches!(
            provider.image_model("MiniMax-H3-Image"),
            Err(AiMuxError::NoSuchModel { .. })
        ));
    }

    #[cfg(all(
        feature = "preset",
        not(feature = "minimax-image"),
        not(feature = "minimax-video")
    ))]
    {
        let desc = package_descriptor("minimax").expect("minimax preset enabled");
        assert_eq!(desc.kind, PackageKind::Preset);
        assert!(!desc.modalities.contains(&ModalityKind::VideoModel));
        let provider = create_provider("minimax", Default::default())?;
        assert!(provider.language_model("MiniMax-M2").is_ok());
        assert!(provider.image_model("MiniMax-H3-Image").is_ok());
        assert!(provider.video_model("MiniMax-H3").unwrap().is_ok());
    }

    #[cfg(all(
        feature = "preset",
        feature = "minimax-video",
        not(feature = "minimax-image")
    ))]
    {
        let desc = package_descriptor("minimax").expect("minimax preset+video overlay enabled");
        assert_eq!(desc.kind, PackageKind::Preset);
        assert!(desc.modalities.contains(&ModalityKind::LanguageModel));
        assert!(desc.modalities.contains(&ModalityKind::ImageModel));
        assert!(desc.modalities.contains(&ModalityKind::VideoModel));
        let provider = create_provider("minimax", Default::default())?;
        assert!(provider.language_model("MiniMax-M2").is_ok());
        assert!(provider.image_model("MiniMax-H3-Image").is_ok());
        assert!(provider.video_model("MiniMax-H3").unwrap().is_ok());
    }

    #[cfg(feature = "vertex")]
    {
        let vertex_desc =
            package_descriptor("google_vertex").expect("google_vertex descriptor enabled");
        let vertex = construct_enabled_provider("google_vertex", &vertex_desc)?;
        assert!(vertex.language_model("gemini-2.5-flash").is_ok());
    }
    #[cfg(feature = "vertex-anthropic")]
    {
        let claude = aimux_providers::vertex::create_google_vertex_anthropic(
            aimux_providers::vertex::VertexAnthropicProviderSettings {
                base_url: Some("https://api.example.test/v1".to_owned()),
                ..Default::default()
            },
        )?;
        assert!(claude.language_model("claude-sonnet-4@20250514").is_ok());
    }

    #[cfg(feature = "full")]
    {
        assert_eq!(enabled, catalog::package_ids());
    }

    #[cfg(not(any(
        feature = "anthropic",
        feature = "anthropic-aws",
        feature = "google",
        feature = "vertex",
        feature = "openai",
        feature = "azure",
        feature = "codex",
        feature = "openai-compatible",
        feature = "preset",
        feature = "bedrock",
        feature = "cohere",
        feature = "deepseek",
        feature = "groq",
        feature = "huggingface",
        feature = "mistral",
        feature = "open-responses",
        feature = "xai",
        feature = "aws-polly",
        feature = "elevenlabs-speech",
        feature = "elevenlabs-transcription",
        feature = "deepgram",
        feature = "cartesia-speech",
        feature = "cartesia-transcription",
        feature = "assemblyai",
        feature = "revai",
        feature = "hume",
        feature = "gladia",
        feature = "lmnt",
        feature = "minimax-image",
        feature = "minimax-video",
        feature = "fal-image",
        feature = "fal-video",
        feature = "fal-transcription",
        feature = "bytedance-image",
        feature = "bytedance-video",
        feature = "replicate-image",
        feature = "replicate-video",
        feature = "luma",
        feature = "prodia-image",
        feature = "prodia-video",
        feature = "black-forest-labs",
        feature = "klingai",
        feature = "stability",
        feature = "recraft",
        feature = "runwayml",
        feature = "typesafe",
        feature = "parallel-ai-search",
        feature = "parallel-ai-decision",
        feature = "voyage-embedding",
        feature = "voyage-reranking",
        feature = "jina-ai",
        feature = "google-pse",
        feature = "dataforseo",
        feature = "searxng",
        feature = "linkup",
        feature = "tavily",
        feature = "you-com",
        feature = "tinyfish",
        feature = "firecrawl",
        feature = "exa-ai",
        feature = "serper"
    )))]
    {
        assert!(
            enabled.is_empty(),
            "expected 0 enabled packages, got {enabled:?}"
        );
        assert!(descriptors.is_empty());
        assert!(offline_names.is_empty());
    }

    Ok(())
}

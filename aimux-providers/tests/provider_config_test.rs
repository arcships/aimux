use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::sync::{Arc, Mutex};

use aimux_provider::error::AiMuxError;
use aimux_provider::options::CallOptions;
use aimux_provider_utils::fetch::{Fetch, FetchError, FetchRequest, FetchResponse};
use aimux_provider_utils::{ModalityKind, PackageKind, StringOrEnv};
use aimux_providers::{
    CodexModeSpec, EnvLookupPolicy, ProviderConfigDocument, ProviderConfigSettings,
    ProviderEntrySpec, is_offline_provider_supported, package_descriptor, package_descriptors,
    package_ids, provider_api_key_env, provider_default_base_url, provider_from_config,
    provider_from_config_with_policy, provider_from_config_with_transport, provider_names,
    provider_reads_ambient_credentials, providers_from_config, providers_from_config_with_policy,
};
use futures::future::BoxFuture;
use serde_json::json;
use serial_test::serial;

struct EnvGuard {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvGuard {
    fn set(name: &'static str, value: Option<&str>) -> Self {
        let previous = std::env::var_os(name);
        // SAFETY: Serialized with `#[serial]` across env-touching tests using unique names.
        unsafe {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
        Self { name, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: Restores previous process env state while serialized.
        unsafe {
            match &self.previous {
                Some(prev) => std::env::set_var(self.name, prev),
                None => std::env::remove_var(self.name),
            }
        }
    }
}

#[derive(Default)]
struct CaptureFetch {
    requests: Mutex<Vec<(String, Option<String>)>>,
}

impl CaptureFetch {
    fn last_request(&self) -> (String, Option<String>) {
        self.requests
            .lock()
            .unwrap()
            .last()
            .expect("captured request")
            .clone()
    }
}

impl Fetch for CaptureFetch {
    fn fetch<'a, 'f>(
        &'a self,
        request: FetchRequest,
    ) -> BoxFuture<'f, Result<FetchResponse, FetchError>>
    where
        'a: 'f,
        Self: 'f,
    {
        let auth = request
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let url = request.url.to_string();
        self.requests.lock().unwrap().push((url, auth));
        Box::pin(async move { Err(FetchError::Other("captured transport".into())) })
    }
}

#[test]
fn package_descriptors_cover_all_packages_in_sorted_order_and_match_helpers() {
    let descriptors = package_descriptors();
    assert_eq!(descriptors.len(), 334);
    assert!(descriptors.windows(2).all(|pair| pair[0].id < pair[1].id));

    let ids: BTreeSet<&str> = descriptors.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids.len(), descriptors.len());
    assert!(ids.contains("openai_compatible"));
    assert!(ids.contains("jev"));
    let mut expected_ids = provider_names();
    expected_ids.push("openai_compatible");
    expected_ids.sort_unstable();
    assert_eq!(package_ids(), expected_ids);
    for name in provider_names() {
        assert!(ids.contains(name), "missing descriptor for {name}");
        let desc = package_descriptor(name).expect("descriptor present");
        assert_eq!(
            desc.api_key_env.as_deref(),
            provider_api_key_env(name),
            "api_key_env parity for {name}"
        );
        assert_eq!(
            desc.default_base_url.as_deref(),
            provider_default_base_url(name),
            "default_base_url parity for {name}"
        );
    }

    let openai = package_descriptor("openai").unwrap();
    assert_eq!(openai.kind, PackageKind::Native);
    assert!(openai.supports_default_instance);
    assert!(openai.supports_discovery);
    assert!(openai.supports_files);
    assert!(!openai.supports_skills);
    assert_eq!(openai.default_method, Some(ModalityKind::LanguageModel));
    assert_eq!(
        openai.language_apis,
        vec![
            aimux_provider_utils::LanguageApi::Chat,
            aimux_provider_utils::LanguageApi::Responses,
            aimux_provider_utils::LanguageApi::Completion,
        ]
    );

    let anthropic = package_descriptor("anthropic").unwrap();
    assert!(anthropic.supports_files);
    assert!(anthropic.supports_skills);
    assert_eq!(
        anthropic.language_apis,
        vec![
            aimux_provider_utils::LanguageApi::Messages,
            aimux_provider_utils::LanguageApi::Chat,
        ]
    );

    let compat = package_descriptor("openai_compatible").unwrap();
    assert_eq!(compat.kind, PackageKind::Protocol);
    assert!(!compat.supports_default_instance);
    assert!(compat.modalities.contains(&ModalityKind::Decision));
    assert!(
        compat
            .settings
            .iter()
            .any(|s| s.name == "baseUrl" && s.required)
    );
    assert!(
        compat
            .settings
            .iter()
            .any(|s| s.name == "name" && !s.required)
    );

    let responses = package_descriptor("open_responses").unwrap();
    assert_eq!(responses.kind, PackageKind::Protocol);
    assert!(!responses.supports_default_instance);
    assert_eq!(responses.default_method, Some(ModalityKind::LanguageModel));
    assert_eq!(
        responses.language_apis,
        vec![aimux_provider_utils::LanguageApi::Responses]
    );
    assert!(
        responses
            .settings
            .iter()
            .any(|s| s.name == "baseUrl" && s.required)
    );
    assert!(
        responses
            .settings
            .iter()
            .any(|s| s.name == "name" && !s.required)
    );
    assert_eq!(
        package_descriptor("open-responses").map(|d| d.id),
        Some("open_responses".to_string())
    );

    let azure = package_descriptor("azure").unwrap();
    assert!(azure.modalities.contains(&ModalityKind::Decision));

    let jev = package_descriptor("jev").unwrap();
    assert_eq!(jev.kind, PackageKind::Native);
    assert!(jev.supports_default_instance);
    assert_eq!(jev.default_method, Some(ModalityKind::Decision));
    assert_eq!(jev.api_key_env.as_deref(), Some("TYPESAFE_API_KEY"));

    for preset in [
        "cloudflare_workers_ai",
        "openrouter",
        "hosted_vllm",
        "ollama_cloud",
        "databricks",
    ] {
        let desc = package_descriptor(preset).unwrap();
        assert_eq!(desc.kind, PackageKind::Preset);
        assert!(
            desc.modalities.contains(&ModalityKind::Decision),
            "{preset} should advertise Decision modality"
        );
    }

    let typesafe = package_descriptor("typesafe").unwrap();
    assert_eq!(typesafe.kind, PackageKind::Native);
    assert!(typesafe.supports_default_instance);
    assert_eq!(typesafe.default_method, Some(ModalityKind::Decision));
    assert_eq!(typesafe.api_key_env.as_deref(), Some("TYPESAFE_AI_API_KEY"));
    assert_eq!(
        typesafe.base_url_env.as_deref(),
        Some("TYPESAFE_AI_BASE_URL")
    );
    assert_eq!(
        typesafe.default_base_url.as_deref(),
        Some("https://api.typesafe.ai/v1")
    );

    let parallel_ai = package_descriptor("parallel_ai").unwrap();
    assert!(parallel_ai.supports_default_instance);
    assert_eq!(parallel_ai.default_method, Some(ModalityKind::SearchModel));
    assert!(parallel_ai.modalities.contains(&ModalityKind::Decision));

    let vertex = package_descriptor("google_vertex").unwrap();
    assert!(vertex.modalities.contains(&ModalityKind::Decision));
    let cloudflare = package_descriptor("cloudflare_workers_ai").unwrap();
    assert_eq!(cloudflare.template_params.len(), 1);
    assert_eq!(cloudflare.template_params[0].name, "account_id");

    let cartesia = package_descriptor("cartesia").unwrap();
    assert_eq!(cartesia.default_method, None);
}

#[test]
fn language_apis_are_exposed_across_language_vendors() {
    use aimux_provider_utils::LanguageApi;

    let cases: &[(&str, LanguageApi)] = &[
        ("openai", LanguageApi::Chat),
        ("openai", LanguageApi::Responses),
        ("openai", LanguageApi::Completion),
        ("anthropic", LanguageApi::Messages),
        ("anthropic", LanguageApi::Chat),
        ("anthropic_aws", LanguageApi::Messages),
        ("anthropic_aws", LanguageApi::Chat),
        ("azure", LanguageApi::Chat),
        ("azure", LanguageApi::Responses),
        ("codex", LanguageApi::Responses),
        ("xai", LanguageApi::Responses),
        ("huggingface", LanguageApi::Responses),
        ("google", LanguageApi::Chat),
        ("google_vertex", LanguageApi::Chat),
        ("amazon_bedrock", LanguageApi::Chat),
        ("mistral", LanguageApi::Chat),
        ("groq", LanguageApi::Chat),
        ("deepseek", LanguageApi::Chat),
        ("cohere", LanguageApi::Chat),
        ("ollama", LanguageApi::Chat),
        ("ollama", LanguageApi::Completion),
    ];
    for &(package, api) in cases {
        let provider = aimux_providers::create_provider(package, Default::default()).unwrap();
        let model = provider
            .language_model_with_api(api, "model-id")
            .unwrap_or_else(|| panic!("{package} missing language api {api:?}"))
            .unwrap();
        assert_eq!(model.model_id(), "model-id");
    }

    let google = aimux_providers::create_provider("google", Default::default()).unwrap();
    assert!(
        google
            .language_model_with_api(LanguageApi::Responses, "m")
            .is_none()
    );

    let compat = provider_from_config(&ProviderEntrySpec {
        package: "openai_compatible".into(),
        settings: ProviderConfigSettings {
            name: Some("custom-compat".into()),
            base_url: Some("https://compat.example/v1".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(
        compat
            .language_model_with_api(LanguageApi::Chat, "m")
            .unwrap()
            .unwrap()
            .provider(),
        "custom-compat.chat"
    );
    assert_eq!(
        compat
            .language_model_with_api(LanguageApi::Completion, "m")
            .unwrap()
            .unwrap()
            .provider(),
        "custom-compat.completion"
    );
    assert!(
        compat
            .language_model_with_api(LanguageApi::Responses, "m")
            .is_none()
    );
    assert!(
        compat
            .language_model_with_api(LanguageApi::Messages, "m")
            .is_none()
    );

    let elevenlabs = aimux_providers::create_provider("elevenlabs", Default::default()).unwrap();
    for api in [
        LanguageApi::Chat,
        LanguageApi::Responses,
        LanguageApi::Completion,
        LanguageApi::Messages,
    ] {
        assert!(elevenlabs.language_model_with_api(api, "m").is_none());
    }
}

#[test]
fn providers_from_config_isolates_multiple_instances_of_same_package() {
    let doc: ProviderConfigDocument = serde_json::from_value(json!({
        "providers": {
            "work": {
                "package": "openai",
                "settings": {
                    "name": "openai-work",
                    "baseUrl": "https://work.example/v1",
                    "apiKey": "sk-work",
                    "organization": "org-work"
                }
            },
            "personal": {
                "package": "openai",
                "settings": {
                    "name": "openai-personal",
                    "baseUrl": "https://personal.example/v1",
                    "apiKey": "sk-personal",
                    "project": "proj-personal"
                }
            },
            "compatDefaultName": {
                "package": "openai_compatible",
                "settings": {
                    "baseUrl": "https://compat.example/v1"
                }
            }
        }
    }))
    .unwrap();

    let providers = providers_from_config(&doc).unwrap();
    assert_eq!(providers.len(), 3);

    let env_doc: ProviderConfigDocument = serde_json::from_value(json!({
        "providers": {
            "blocked": {
                "package": "openai",
                "settings": { "apiKey": { "env": "AIMUX_POLICY_VAR" } }
            }
        }
    }))
    .unwrap();
    assert!(matches!(
        providers_from_config_with_policy(&env_doc, &EnvLookupPolicy::DenyAll),
        Err(AiMuxError::InvalidArgument { .. })
    ));
    assert_eq!(
        providers["work"]
            .language_model("gpt-4o")
            .unwrap()
            .provider(),
        "openai-work.responses"
    );
    assert_eq!(
        providers["personal"]
            .language_model("gpt-4o")
            .unwrap()
            .provider(),
        "openai-personal.responses"
    );
    assert_eq!(
        providers["compatDefaultName"]
            .language_model("m1")
            .unwrap()
            .provider(),
        "compatDefaultName.chat"
    );
}

#[tokio::test]
#[serial]
async fn env_references_respect_policy_and_do_not_parse_env_prefix_strings() {
    let _guard = EnvGuard::set("AIMUX_TEST_CONFIG_KEY", Some("resolved-secret"));
    let _missing = EnvGuard::set("AIMUX_TEST_MISSING_KEY", None);

    let env_spec: ProviderEntrySpec = serde_json::from_value(json!({
        "package": "openai_compatible",
        "settings": {
            "name": "gw",
            "baseUrl": "https://gw.example/v1",
            "apiKey": { "env": "AIMUX_TEST_CONFIG_KEY" }
        }
    }))
    .unwrap();

    assert!(matches!(
        provider_from_config_with_policy(&env_spec, &EnvLookupPolicy::DenyAll),
        Err(AiMuxError::InvalidArgument { .. })
    ));
    assert!(matches!(
        provider_from_config_with_policy(&env_spec, &EnvLookupPolicy::allow_list(["OTHER_KEY"])),
        Err(AiMuxError::InvalidArgument { .. })
    ));

    let capture = Arc::new(CaptureFetch::default());
    let allowed = provider_from_config_with_transport(
        &env_spec,
        &EnvLookupPolicy::allow_list(["AIMUX_TEST_CONFIG_KEY"]),
        Some(capture.clone()),
    )
    .unwrap();
    let _ = allowed
        .language_model("m1")
        .unwrap()
        .do_generate(&CallOptions::new(vec![]))
        .await;
    assert_eq!(
        capture.last_request().1.as_deref(),
        Some("Bearer resolved-secret")
    );

    // Legacy "env:..." string literals are sent verbatim rather than resolving env vars.
    let literal_prefix_spec: ProviderEntrySpec = serde_json::from_value(json!({
        "package": "openai_compatible",
        "settings": {
            "name": "gw",
            "baseUrl": "https://gw.example/v1",
            "apiKey": "env:AIMUX_TEST_CONFIG_KEY"
        }
    }))
    .unwrap();
    let capture_literal = Arc::new(CaptureFetch::default());
    let literal_provider = provider_from_config_with_transport(
        &literal_prefix_spec,
        &EnvLookupPolicy::DenyAll,
        Some(capture_literal.clone()),
    )
    .unwrap();
    let _ = literal_provider
        .language_model("m1")
        .unwrap()
        .do_generate(&CallOptions::new(vec![]))
        .await;
    assert_eq!(
        capture_literal.last_request().1.as_deref(),
        Some("Bearer env:AIMUX_TEST_CONFIG_KEY")
    );

    let missing_spec: ProviderEntrySpec = serde_json::from_value(json!({
        "package": "openai",
        "settings": { "apiKey": { "env": "AIMUX_TEST_MISSING_KEY" } }
    }))
    .unwrap();
    let missing_err = provider_from_config(&missing_spec).err().unwrap();
    assert!(matches!(missing_err, AiMuxError::LoadApiKey { .. }));

    let invalid_env = ProviderEntrySpec {
        package: "openai".into(),
        settings: ProviderConfigSettings {
            api_key: Some(StringOrEnv::env("123_BAD")),
            ..Default::default()
        },
    };
    assert!(matches!(
        provider_from_config(&invalid_env),
        Err(AiMuxError::InvalidArgument { .. })
    ));
}

#[test]
fn open_responses_config_defaults_name_and_requires_base_url_and_normalizes_hyphen_alias() {
    use aimux_provider_utils::LanguageApi;

    let provider = provider_from_config(&ProviderEntrySpec {
        package: "open_responses".into(),
        settings: ProviderConfigSettings {
            name: Some("lmstudio".into()),
            base_url: Some("http://localhost:1234/v1".into()),
            api_key: Some("local-key".into()),
            ..Default::default()
        },
    })
    .unwrap();
    let model = provider
        .language_model_with_api(LanguageApi::Responses, "m")
        .unwrap()
        .unwrap();
    assert_eq!(model.provider(), "lmstudio.responses");
    assert!(
        provider
            .language_model_with_api(LanguageApi::Chat, "m")
            .is_none()
    );

    let hyphen = provider_from_config(&ProviderEntrySpec {
        package: "open-responses".into(),
        settings: ProviderConfigSettings {
            name: Some("hyphen".into()),
            base_url: Some("http://localhost:1234/v1".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(
        hyphen.language_model("m").unwrap().provider(),
        "hyphen.responses"
    );

    let default_name = provider_from_config(&ProviderEntrySpec {
        package: "open_responses".into(),
        settings: ProviderConfigSettings {
            base_url: Some("http://localhost:1234/v1".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(
        default_name.language_model("m").unwrap().provider(),
        "open_responses.responses"
    );

    let missing_base_url = provider_from_config(&ProviderEntrySpec {
        package: "open_responses".into(),
        settings: ProviderConfigSettings {
            name: Some("only-name".into()),
            ..Default::default()
        },
    });
    assert!(matches!(
        missing_base_url,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    // The built-in factory accepts the protocol package with an explicit base_url.
    let builtin = aimux_providers::create_provider(
        "open-responses",
        aimux_providers::preset::PresetSettings {
            base_url: Some("http://localhost:1234/v1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        builtin.language_model("m").unwrap().provider(),
        "open_responses.responses"
    );
    assert!(matches!(
        aimux_providers::create_provider("open_responses", Default::default()),
        Err(AiMuxError::InvalidArgument { .. })
    ));
}

#[test]
fn config_loader_media_presets_keep_native_image_and_video_overlays() {
    let bytedance = provider_from_config(&ProviderEntrySpec {
        package: "bytedance".into(),
        settings: ProviderConfigSettings {
            api_key: Some("ark-key".into()),
            base_url: Some("https://ark.example/api/v3".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(
        bytedance
            .image_model("seedream")
            .unwrap()
            .max_images_per_call(),
        Some(1)
    );
    assert!(bytedance.video_model("seedance").unwrap().is_ok());

    for package in [
        "minimax",
        "minimax_cn",
        "minimax_coding_plan",
        "minimax_cn_coding_plan",
    ] {
        let minimax = provider_from_config(&ProviderEntrySpec {
            package: package.into(),
            settings: ProviderConfigSettings {
                api_key: Some("mm-key".into()),
                ..Default::default()
            },
        })
        .unwrap();
        assert_eq!(
            minimax
                .image_model("MiniMax-H3-Image")
                .unwrap()
                .max_images_per_call(),
            Some(1),
            "{package}"
        );
        // Non-native image IDs keep the preset's OpenAI-compatible factory.
        assert_eq!(
            minimax
                .image_model("relay-image")
                .unwrap()
                .max_images_per_call(),
            Some(10),
            "{package}"
        );
        assert!(
            minimax.video_model("MiniMax-H3").unwrap().is_ok(),
            "{package}"
        );
    }
}

#[test]
fn supports_specialized_packages_modes_and_strict_validation() {
    let codex_sub = provider_from_config(&ProviderEntrySpec {
        package: "codex".into(),
        settings: ProviderConfigSettings {
            codex_mode: Some(CodexModeSpec::ChatGptAccount {
                token: "tok-123".into(),
                account_id: Some("acct-1".into()),
            }),
            originator: Some("custom-client".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(
        codex_sub
            .language_model("gpt-5.2-codex")
            .unwrap()
            .provider(),
        "codex.responses"
    );

    let codex_conflict = provider_from_config(&ProviderEntrySpec {
        package: "codex".into(),
        settings: ProviderConfigSettings {
            api_key: Some("k".into()),
            codex_mode: Some(CodexModeSpec::ApiKey { api_key: None }),
            ..Default::default()
        },
    });
    assert!(matches!(
        codex_conflict,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    let anthropic_token = provider_from_config(&ProviderEntrySpec {
        package: "anthropic".into(),
        settings: ProviderConfigSettings {
            auth_token: Some("bearer-tok".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert!(anthropic_token.language_model("claude-sonnet-4-5").is_ok());

    assert!(
        provider_from_config(&ProviderEntrySpec {
            package: "azure".into(),
            settings: ProviderConfigSettings {
                resource_name: Some("my-res".into()),
                api_version: Some("2025-01-01-preview".into()),
                use_deployment_based_urls: Some(true),
                access_token: Some("entra-tok".into()),
                ..Default::default()
            },
        })
        .is_ok()
    );

    assert!(
        provider_from_config(&ProviderEntrySpec {
            package: "amazon_bedrock".into(),
            settings: ProviderConfigSettings {
                region: Some("us-east-1".into()),
                access_key_id: Some("AKIAEXAMPLE".into()),
                secret_access_key: Some("secret-example".into()),
                ..Default::default()
            },
        })
        .is_ok()
    );

    assert!(
        provider_from_config(&ProviderEntrySpec {
            package: "google_vertex".into(),
            settings: ProviderConfigSettings {
                project: Some("my-proj".into()),
                location: Some("us-central1".into()),
                ..Default::default()
            },
        })
        .is_ok()
    );

    let jev_capture = Arc::new(CaptureFetch::default());
    let jev = provider_from_config_with_transport(
        &ProviderEntrySpec {
            package: "jev".into(),
            settings: ProviderConfigSettings {
                api_key: Some("ts-key".into()),
                endpoint: Some("https://jev.example/v1/systemone".into()),
                probability_source: Some("native".into()),
                ..Default::default()
            },
        },
        &EnvLookupPolicy::AllowAll,
        Some(jev_capture.clone()),
    )
    .unwrap();
    assert!(jev.decision_model("systemone").unwrap().is_ok());

    let typesafe_capture = Arc::new(CaptureFetch::default());
    let typesafe = provider_from_config_with_transport(
        &ProviderEntrySpec {
            package: "typesafe".into(),
            settings: ProviderConfigSettings {
                api_key: Some("ts-key".into()),
                base_url: Some("https://ts.example/v1/".into()),
                ..Default::default()
            },
        },
        &EnvLookupPolicy::AllowAll,
        Some(typesafe_capture),
    )
    .unwrap();
    assert_eq!(
        typesafe
            .decision_model("jev-latest")
            .unwrap()
            .unwrap()
            .provider(),
        "typesafe.decision"
    );

    let cloudflare = provider_from_config(&ProviderEntrySpec {
        package: "cloudflare_workers_ai".into(),
        settings: ProviderConfigSettings {
            params: HashMap::from([("account_id".into(), "acct-123".into())]),
            ..Default::default()
        },
    })
    .unwrap();
    assert!(cloudflare.language_model("@cf/meta/llama").is_ok());

    // Rejects unsupported field per package.
    let bad_field = provider_from_config(&ProviderEntrySpec {
        package: "anthropic".into(),
        settings: ProviderConfigSettings {
            organization: Some("not-allowed".into()),
            ..Default::default()
        },
    });
    assert!(matches!(bad_field, Err(AiMuxError::InvalidArgument { .. })));

    let lone_session_token = provider_from_config(&ProviderEntrySpec {
        package: "anthropic_aws".into(),
        settings: ProviderConfigSettings {
            session_token: Some("explicit-tok".into()),
            region: Some("us-east-1".into()),
            workspace_id: Some("ws".into()),
            ..Default::default()
        },
    });
    assert!(matches!(
        lone_session_token,
        Err(AiMuxError::InvalidArgument { .. })
    ));

    let default_compat = provider_from_config(&ProviderEntrySpec {
        package: "openai_compatible".into(),
        settings: ProviderConfigSettings {
            base_url: Some("https://compat.example/v1".into()),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(
        default_compat.language_model("m").unwrap().provider(),
        "openai_compatible.chat"
    );

    let empty_key_doc = ProviderConfigDocument {
        providers: [(
            " ".to_string(),
            ProviderEntrySpec {
                package: "openai".into(),
                settings: ProviderConfigSettings::default(),
            },
        )]
        .into_iter()
        .collect(),
    };
    assert!(matches!(
        providers_from_config(&empty_key_doc),
        Err(AiMuxError::InvalidArgument { .. })
    ));

    let unknown_pkg = provider_from_config(&ProviderEntrySpec {
        package: "nonexistent_vendor".into(),
        settings: ProviderConfigSettings::default(),
    });
    assert!(matches!(
        unknown_pkg,
        Err(AiMuxError::NoSuchProvider { .. })
    ));
}

#[test]
fn debug_formatting_redacts_all_secret_literals_and_headers() {
    let doc: ProviderConfigDocument = serde_json::from_value(json!({
        "providers": {
            "secret_test": {
                "package": "codex",
                "settings": {
                    "codexMode": {
                        "type": "chatGptAccount",
                        "token": "top-secret-codex-token",
                        "accountId": "acct-visible"
                    },
                    "headers": {
                        "x-secret-header": "do-not-print-header-value"
                    }
                }
            },
            "anthropic_secret": {
                "package": "anthropic",
                "settings": {
                    "apiKey": "sk-ant-literal-secret",
                    "authToken": "tok-literal-secret"
                }
            }
        }
    }))
    .unwrap();

    let dbg = format!("{doc:?}");
    assert!(!dbg.contains("top-secret-codex-token"));
    assert!(!dbg.contains("do-not-print-header-value"));
    assert!(!dbg.contains("sk-ant-literal-secret"));
    assert!(!dbg.contains("tok-literal-secret"));
    assert!(dbg.contains("[REDACTED]"));
}

/// The packages that read credentials from the environment besides their
/// `api_key` setting. Pinned here so a new one cannot appear or disappear
/// without the descriptor table and the offline recipe table agreeing.
const AMBIENT_CREDENTIAL_PACKAGES: [&str; 8] = [
    "amazon_bedrock",
    "anthropic_aws",
    "aws_polly",
    "azure",
    "codex",
    "dataforseo",
    "google_pse",
    "google_vertex",
];

#[test]
fn ambient_credential_packages_match_the_descriptor_flags() {
    let descriptors = package_descriptors();
    let mut actual: Vec<&str> = descriptors
        .iter()
        .filter(|descriptor| descriptor.kind == PackageKind::Native)
        .map(|descriptor| descriptor.id.as_str())
        .filter(|id| provider_reads_ambient_credentials(id))
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, AMBIENT_CREDENTIAL_PACKAGES);
}

#[test]
fn ambient_credential_packages_match_offline_exclusions() {
    for descriptor in package_descriptors() {
        if descriptor.kind != PackageKind::Native {
            continue;
        }
        let ambient = provider_reads_ambient_credentials(&descriptor.id);
        let offline = is_offline_provider_supported(&descriptor.id);
        // `codex` has its own offline recipe even though it reads ambient
        // credentials; `searxng` has no default endpoint and needs none.
        assert_eq!(
            ambient && descriptor.id != "codex",
            !offline && descriptor.id != "searxng",
            "offline recipe and ambient credential flag disagree for {}",
            descriptor.id
        );
    }
}

#[test]
fn package_descriptor_accepts_hyphenated_package_spellings() {
    for (alias, canonical) in [
        ("amazon-bedrock", "amazon_bedrock"),
        ("google-vertex", "google_vertex"),
        ("open-responses", "open_responses"),
    ] {
        assert_eq!(
            package_descriptor(alias).map(|descriptor| descriptor.id),
            Some(canonical.to_owned())
        );
        assert_eq!(
            provider_reads_ambient_credentials(alias),
            provider_reads_ambient_credentials(canonical),
            "ambient credential flag disagreed for {alias}"
        );
        assert_eq!(
            provider_api_key_env(alias),
            provider_api_key_env(canonical),
            "api_key_env disagreed for {alias}"
        );
        assert_eq!(
            provider_default_base_url(alias),
            provider_default_base_url(canonical),
            "default_base_url disagreed for {alias}"
        );
        assert_eq!(
            is_offline_provider_supported(alias),
            is_offline_provider_supported(canonical),
            "offline support disagreed for {alias}"
        );
    }
}

#[test]
fn every_entry_point_reports_groq_chat() {
    use aimux_provider::{LanguageModel, Provider};
    use aimux_providers::groq::groq;

    assert_eq!(
        groq().chat("llama-3.3-70b-versatile").provider(),
        "groq.chat"
    );
    assert_eq!(groq().call("m").provider(), "groq.chat");
    assert_eq!(groq().language_model("m").unwrap().provider(), "groq.chat");
    // The registry entry point and the preset build the same identity.
    let model =
        aimux_providers::create_provider("groq", aimux_providers::PresetSettings::default())
            .unwrap()
            .language_model("m")
            .unwrap();
    assert_eq!(model.provider(), "groq.chat");
}

/// OpenAI exposes a native decision model. DeepSeek has no decision model.
#[test]
fn factory_is_explicit_and_preserves_the_provider_boundary() {
    use aimux_provider::decision_model::DecisionQuestionType;
    use aimux_providers::{PresetSettings, create_provider};

    let provider = create_provider(
        "openai",
        PresetSettings {
            api_key: Some("key".to_string().into()),
            ..Default::default()
        },
    )
    .unwrap();
    let model = provider
        .decision_model("deployment-alias")
        .unwrap()
        .unwrap();
    assert_eq!(model.model_id(), "deployment-alias");
    assert_eq!(model.provider(), "openai");
    assert_eq!(
        model.supported_question_types(),
        DecisionQuestionType::LANGUAGE_MODEL
    );
    assert!(matches!(
        provider.decision_model(" "),
        Some(Err(AiMuxError::InvalidArgument { .. }))
    ));
    let other = create_provider(
        "deepseek",
        PresetSettings {
            api_key: Some("key".to_string().into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(other.decision_model("any").is_none());
}

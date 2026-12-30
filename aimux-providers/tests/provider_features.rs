use aimux_provider::AiMuxError;
use aimux_provider_utils::catalog;
use aimux_providers::{catalogue::normalize_provider_name, create_provider, package_ids};

#[test]
fn create_models_and_resolve_disabled_packages() -> Result<(), AiMuxError> {
    let openai = create_provider("openai", Default::default())?;
    let deepgram = create_provider("deepgram", Default::default())?;
    let tavily = create_provider("tavily", Default::default())?;
    assert_eq!(
        openai.language_model("gpt-4o-mini")?.provider(),
        "openai.responses"
    );
    assert_eq!(
        deepgram.transcription_model("nova-3").unwrap()?.provider(),
        "deepgram.transcription"
    );
    assert_eq!(
        tavily.search_model("tavily").unwrap()?.provider(),
        "tavily.search"
    );

    let enabled = package_ids();
    for id in catalog::package_ids() {
        let normalized = normalize_provider_name(id);
        if enabled.contains(&id) {
            assert_eq!(normalized, catalog::provider_name_exact(id));
            continue;
        }
        assert_eq!(normalized, None, "{id}");
        let Err(AiMuxError::UnsupportedFunctionality(message)) =
            create_provider(id, Default::default())
        else {
            panic!("expected UnsupportedFunctionality for {id}");
        };
        let feature = catalog::lookup_package_feature(id).unwrap();
        assert!(
            message.contains(&format!("feature '{feature}' on aimux-providers")),
            "{message}"
        );
    }
    Ok(())
}

use std::collections::BTreeMap;
use std::sync::Weak;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::provider_registry::*;
use aimux_provider::embedding_model::EmbeddingModel;
use aimux_provider::error::AiMuxError;
use aimux_provider::image_model::ImageModel;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::provider::Provider;
use std::sync::Arc;

struct DropObserverProvider {
    registry: Weak<ProviderRegistry>,
    observed_len_on_drop: Arc<AtomicUsize>,
}

impl Provider for DropObserverProvider {
    fn language_model(&self, id: &str) -> Result<Arc<dyn LanguageModel>, AiMuxError> {
        Err(AiMuxError::no_such_model(id, "languageModel"))
    }

    fn embedding_model(&self, id: &str) -> Result<Arc<dyn EmbeddingModel>, AiMuxError> {
        Err(AiMuxError::no_such_model(id, "embeddingModel"))
    }

    fn image_model(&self, id: &str) -> Result<Arc<dyn ImageModel>, AiMuxError> {
        Err(AiMuxError::no_such_model(id, "imageModel"))
    }
}

impl Drop for DropObserverProvider {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            self.observed_len_on_drop
                .store(registry.provider_ids().len(), Ordering::SeqCst);
        }
    }
}

#[test]
fn in_place_mutations_drop_displaced_providers_outside_write_lock() {
    let registry = Arc::new(create_provider_registry(
        BTreeMap::new(),
        ProviderRegistryOptions::default(),
    ));
    let observed = Arc::new(AtomicUsize::new(usize::MAX));
    let make = || -> Arc<dyn Provider> {
        Arc::new(DropObserverProvider {
            registry: Arc::downgrade(&registry),
            observed_len_on_drop: observed.clone(),
        })
    };

    registry.register("a", make());
    let keys = registry.update_providers(
        &["a".to_string()],
        BTreeMap::from([("b".to_string(), make())]),
        false,
    );
    assert_eq!(keys, vec!["b"]);
    assert_eq!(observed.load(Ordering::SeqCst), 1);

    observed.store(usize::MAX, Ordering::SeqCst);
    let keys = registry.update_providers(
        &[],
        BTreeMap::from([("c".to_string(), make()), ("d".to_string(), make())]),
        true,
    );
    assert_eq!(keys, vec!["c", "d"]);
    assert_eq!(observed.load(Ordering::SeqCst), 2);

    observed.store(usize::MAX, Ordering::SeqCst);
    registry.extend_providers([("c".to_string(), make())]);
    assert_eq!(observed.load(Ordering::SeqCst), 2);

    observed.store(usize::MAX, Ordering::SeqCst);
    registry.replace_providers(BTreeMap::new());
    assert_eq!(observed.load(Ordering::SeqCst), 0);
}

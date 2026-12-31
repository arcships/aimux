//! `GET {base_url}/models` for the providers whose catalogue is the
//! OpenAI-shaped `{ "data": [{ "id", "owned_by", "created" }] }`.

use crate::{HttpRequest, ResponseHandler};
use aimux_provider::AiMuxError;
use aimux_provider::provider::{ModelLimits, RuntimeModel};
use serde_json::Value;

use super::EndpointConfig;

#[derive(serde::Deserialize)]
struct ModelsList {
    #[serde(default)]
    data: Vec<ModelListEntry>,
}

/// One entry of an OpenAI-shaped `/models` list, as aimux reads it.
///
/// The limit keys are read leniently (`Value`, then `as_u64`): they are not
/// part of OpenAI's list schema, and a vendor sending one as a string or a
/// float must not fail the whole list.
#[derive(serde::Deserialize)]
struct ModelListEntry {
    id: String,
    #[serde(default)]
    owned_by: Option<String>,
    #[serde(default)]
    created: Option<u64>,
    /// The context window: OpenRouter (`GET /api/v1/models`) and other
    /// aggregators that copy its list shape.
    #[serde(default)]
    context_length: Option<Value>,
    /// vLLM's `ModelCard.max_model_len`, its input plus output limit.
    #[serde(default)]
    max_model_len: Option<Value>,
    /// OpenRouter's `top_provider`: `max_completion_tokens`, and its own
    /// `context_length` for a list that declares the window only there.
    #[serde(default)]
    top_provider: Option<Value>,
}

/// Which fields a provider recognizes in its model list.
#[derive(Clone, Copy)]
pub enum ModelListLimits {
    Ignore,
    Read,
}

impl ModelListEntry {
    fn limits(&self) -> Option<ModelLimits> {
        let top_provider = |key: &str| {
            self.top_provider
                .as_ref()
                .and_then(|top| top.get(key))
                .and_then(Value::as_u64)
        };
        let context = self
            .context_length
            .as_ref()
            .and_then(Value::as_u64)
            .or_else(|| top_provider("context_length"))
            .or_else(|| self.max_model_len.as_ref().and_then(Value::as_u64));
        let output = top_provider("max_completion_tokens");
        (context.is_some() || output.is_some()).then_some(ModelLimits {
            context,
            output,
            input: None,
        })
    }
}

/// Fetch a single model list with the package's transport and error handler.
///
/// # Errors
/// Returns transport, HTTP and JSON decoding errors from `get_from_api`.
pub async fn get_model_list(
    request: HttpRequest,
    failed_response_handler: ResponseHandler<AiMuxError>,
    limits: ModelListLimits,
) -> Result<Vec<RuntimeModel>, AiMuxError> {
    let response = crate::get_from_api(
        request,
        crate::create_json_response_handler::<ModelsList>(),
        failed_response_handler,
    )
    .await?;
    Ok(response
        .value
        .data
        .into_iter()
        .map(|entry| RuntimeModel {
            limits: match limits {
                ModelListLimits::Ignore => None,
                ModelListLimits::Read => entry.limits(),
            },
            id: entry.id,
            owned_by: entry.owned_by,
            created: entry.created,
        })
        .collect())
}

/// One `GET {base_url}/models` exchange: no retry, no recording. Discovery is
/// not a Core operation and the AI SDK has no equivalent, so a failure is
/// reported to the caller as it happened.
///
/// # Errors
///
/// Returns the header-resolution error (a missing key is `LoadApiKey`),
/// `ApiCall` for HTTP/transport failures and `JsonParse` when the body does
/// not deserialize into the models list.
pub async fn list_data_models(
    config: &EndpointConfig,
    failed_response_handler: ResponseHandler<AiMuxError>,
    limits: ModelListLimits,
) -> Result<Vec<RuntimeModel>, AiMuxError> {
    let exchange = config.exchange(None).await?;
    get_model_list(
        exchange.with_transport(HttpRequest {
            url: exchange.url("/models"),
            headers: exchange.headers(),
            ..Default::default()
        }),
        failed_response_handler,
        limits,
    )
    .await
}

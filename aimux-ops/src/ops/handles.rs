//! Built-in runtime capabilities and their owner-scoped lifetime.

use std::sync::Arc;

use aimux_core::util::download::{create_default_download_function, create_download};
use aimux_provider::{AbortSignal, AiMuxError};
use aimux_provider_utils::fetch::{ProxyConfig, ReqwestFetch};
use aimux_provider_utils::ws::TungsteniteConnector;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::dispatch::{CallFuture, Ctx, Handler, Params, Target, serialize_result};
use crate::envelope::{OpsError, ProtocolError};
use crate::handle::{Entry, HandleId, HandleKind, HandleRegistry};
use crate::op::{Cancellation, OpDescriptor, OpMode, RequestBytePolicy, Scope, TypeRef};

#[derive(Clone, Copy, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "MiddlewareAuditMode")]
pub enum AuditMode {
    #[default]
    Disabled,
    Shared,
    Strict,
}

use crate::ops::operation::EmptyParams;

#[derive(Serialize, schemars::JsonSchema)]
struct HandleResult {
    handle: HandleId,
    kind: HandleKind,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", deny_unknown_fields)]
enum TransportParams {
    #[serde(rename = "fetch")]
    Fetch {
        #[serde(default, deserialize_with = "deserialize_proxy")]
        #[schemars(with = "TransportProxy")]
        proxy: ProxyConfig,
    },
    #[serde(rename = "ws")]
    WebSocket {
        #[serde(default, deserialize_with = "deserialize_proxy")]
        #[schemars(with = "TransportProxy")]
        proxy: ProxyConfig,
    },
    #[serde(rename = "download")]
    Download {
        #[serde(default, rename = "maxBytes")]
        max_bytes: Option<usize>,
    },
}

// The schema uses the canonical proxy configuration, with a closed object.
#[derive(schemars::JsonSchema)]
#[schemars(schema_with = "transport_proxy_schema")]
pub(super) struct TransportProxy;

fn transport_proxy_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut schema = <ProxyConfig as schemars::JsonSchema>::json_schema(generator);
    schema.insert("additionalProperties".into(), false.into());
    schema
}

pub(super) struct ProxySettings(pub ProxyConfig);

impl<'de> Deserialize<'de> for ProxySettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Settings {
            http_url: Option<String>,
            https_url: Option<String>,
            all_url: Option<String>,
            no_proxy: Option<String>,
        }
        let settings: Settings = crate::request::deserialize_object(deserializer)?;
        Ok(Self(ProxyConfig {
            http_url: settings.http_url,
            https_url: settings.https_url,
            all_url: settings.all_url,
            no_proxy: settings.no_proxy,
        }))
    }
}

fn deserialize_proxy<'de, D>(deserializer: D) -> Result<ProxyConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    ProxySettings::deserialize(deserializer).map(|settings| settings.0)
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CredentialParams {
    kind: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MiddlewareParams {
    kind: String,
    trace_store: Option<HandleId>,
    scope_name: Option<String>,
    audit_mode: Option<AuditMode>,
}

fn params<'a, T: DeserializeOwned>(value: impl Into<Params<'a>>) -> Result<T, OpsError> {
    // Do not echo caller-supplied data (in particular credential material).
    crate::dispatch::decode(value).map_err(|error| match error {
        OpsError::Protocol(_) => ProtocolError::invalid_params("invalid parameters").into(),
        other => other,
    })
}

fn unsupported(message: &'static str) -> OpsError {
    OpsError::AiMux(AiMuxError::UnsupportedFunctionality(message.into()))
}

fn insert(ctx: &Ctx, entry: Entry) -> Result<String, OpsError> {
    let kind = entry.kind();
    let id = HandleRegistry::global().insert(ctx.owner, entry)?;
    serialize_result(HandleResult { handle: id, kind })
}

fn abort_create(ctx: Ctx, _target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        insert(&ctx, Entry::Abort(Arc::new(AbortSignal::new())))
    })
}

fn abort_signal(_ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = params(value)?;
        let Target::Handle(Entry::Abort(signal)) = target else {
            return Err(OpsError::Protocol(ProtocolError::InvalidState(
                "abort.signal requires an Abort target".into(),
            )));
        };
        signal.abort();
        serialize_result(())
    })
}

fn transport_create(ctx: Ctx, _target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let entry = match params::<TransportParams>(value)? {
            TransportParams::Fetch { proxy } => Entry::Fetch(Arc::new(ReqwestFetch::new(proxy))),
            TransportParams::WebSocket { proxy } => {
                Entry::WebSocket(Arc::new(TungsteniteConnector::new(proxy)))
            }
            TransportParams::Download { max_bytes } => {
                Entry::Download(Arc::new(create_default_download_function(
                    Some(create_download(max_bytes)),
                    ctx.abort.clone(),
                )))
            }
        };
        insert(&ctx, entry)
    })
}

fn credential_create(_ctx: Ctx, _target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let request: CredentialParams = params(value)?;
        let _ = request.kind;
        // Resolvable callbacks and explicit provider credentials are not built-in
        // RFC-0040 resolvers. The baseline has no such resolver to construct.
        Err(unsupported("built-in credential resolvers are unavailable"))
    })
}

fn middleware_create(ctx: Ctx, _target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let request: MiddlewareParams = params(value)?;
        if request.kind != "trace" {
            return Err(unsupported("requested built-in middleware is unavailable"));
        }
        let id = request.trace_store.ok_or_else(|| {
            OpsError::Protocol(ProtocolError::invalid_params(
                "traceStore must be a decimal handle string",
            ))
        })?;
        // Use the same owner-aware resolver as dispatch, including when the
        // store is dropped between preflight and handler execution.
        let Entry::TraceStore(store) =
            HandleRegistry::global().get(ctx.owner, id, &[HandleKind::TraceStore])?
        else {
            unreachable!("typed resolver returned a different kind")
        };
        let mode = request
            .audit_mode
            .map(|mode| match mode {
                AuditMode::Disabled => aimux_core::trace::store::TraceAuditMode::Off,
                AuditMode::Shared => aimux_core::trace::store::TraceAuditMode::Shared,
                AuditMode::Strict => aimux_core::trace::store::TraceAuditMode::Strict,
            })
            .unwrap_or_else(|| store.audit_mode());
        insert(
            &ctx,
            Entry::Middleware(Arc::new(crate::handle::Middleware::Language(Arc::new(
                TraceMiddleware {
                    store,
                    scope_name: request.scope_name,
                    audit_mode: mode,
                },
            )))),
        )
    })
}

struct TraceMiddleware {
    store: Arc<aimux_core::trace::RingTraceStore>,
    scope_name: Option<String>,
    audit_mode: aimux_core::trace::store::TraceAuditMode,
}

impl aimux_provider::language_model_middleware::LanguageModelMiddleware for TraceMiddleware {
    fn wrap_model(
        &self,
        model: Arc<dyn aimux_provider::LanguageModel>,
    ) -> Option<Arc<dyn aimux_provider::LanguageModel>> {
        use aimux_core::trace::store::TraceAuditMode;
        let mut layer = aimux_core::trace::TraceLayer::new(model, self.store.clone());
        if let Some(name) = &self.scope_name {
            layer = layer.with_scope_name(name);
        }
        match self.audit_mode {
            TraceAuditMode::Off => {}
            TraceAuditMode::Shared => layer = layer.with_rules_auditor(false),
            TraceAuditMode::Strict => layer = layer.with_rules_auditor(true),
        }
        Some(Arc::new(layer))
    }
}

// Dispatch owns raw-ID admission and teardown before ordinary handle lookup.
fn drop_requires_id(_ctx: Ctx, _target: Target, _value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async {
        Err(OpsError::Protocol(ProtocolError::InvalidState(
            "dispatch must route handle.drop before handle lookup".into(),
        )))
    })
}

pub(crate) static OPS: &[OpDescriptor] = &[
    OpDescriptor {
        name: "abort.create",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<HandleResult>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_provider::abort_signal::AbortSignal::new"],
    },
    OpDescriptor {
        name: "abort.signal",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::Abort],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<()>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_provider::abort_signal::AbortSignal::abort"],
    },
    OpDescriptor {
        name: "transport.create",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[],
        request_type: TypeRef::of::<TransportParams>(),
        result_type: TypeRef::of::<HandleResult>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &[
            "aimux_provider_utils::fetch::ReqwestFetch::new",
            "aimux_provider_utils::ws::TungsteniteConnector::new",
            "aimux_core::util::download::create_download",
            "aimux_core::util::download::create_default_download_function",
        ],
    },
    OpDescriptor {
        name: "credential.create",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[],
        request_type: TypeRef::of::<CredentialParams>(),
        result_type: TypeRef::of::<HandleResult>(),
        event_type: None,
        scope: Scope::Future,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &[],
    },
    OpDescriptor {
        name: "middleware.create",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[],
        request_type: TypeRef::of::<MiddlewareParams>(),
        result_type: TypeRef::of::<HandleResult>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[(&["traceStore"], &[HandleKind::TraceStore])],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_core::trace::TraceLayer::new"],
    },
    OpDescriptor {
        name: crate::dispatch::HANDLE_DROP,
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[
            HandleKind::Provider,
            HandleKind::Registry,
            HandleKind::Language,
            HandleKind::Embedding,
            HandleKind::Image,
            HandleKind::Speech,
            HandleKind::Transcription,
            HandleKind::Reranking,
            HandleKind::Video,
            HandleKind::Search,
            HandleKind::Files,
            HandleKind::Operation,
            HandleKind::Abort,
            HandleKind::Fetch,
            HandleKind::WebSocket,
            HandleKind::Download,
            HandleKind::CredentialResolver,
            HandleKind::Middleware,
            HandleKind::TraceStore,
            HandleKind::Recorder,
            HandleKind::SessionStore,
            HandleKind::ReplaySession,
            HandleKind::Decision,
        ],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<()>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_ops::handle::HandleRegistry::remove"],
    },
];
pub(crate) fn register(registry: &mut Vec<(&'static OpDescriptor, Handler)>) {
    registry.extend(OPS.iter().zip([
        Handler::Call(abort_create),
        Handler::Call(abort_signal),
        Handler::Call(transport_create),
        Handler::Call(credential_create),
        Handler::Call(middleware_create),
        Handler::Call(drop_requires_id),
    ]));
}

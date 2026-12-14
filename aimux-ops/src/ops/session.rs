//! Session grouping and queries backed by the core session index.

use std::sync::Arc;

use aimux_devtools::devtools::SessionTracker;
use aimux_devtools::session::SessionStore;
use serde::{Deserialize, Serialize};

use crate::dispatch::serialize_result as json;
use crate::dispatch::{CallFuture, Ctx, Handler, Params, Target, decode};
use crate::envelope::{BindingError, OpsError};
use crate::handle::{Entry, HandleId, HandleKind, HandleRegistry};
use crate::op::{Cancellation, OpDescriptor, OpMode, RequestBytePolicy, Scope, TypeRef};
use crate::ops::operation::EmptyParams;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SessionStoreCreateParams {
    infer: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SessionStoreCallsParams {
    session_id: String,
}

#[derive(Serialize, schemars::JsonSchema)]
struct SessionStoreHandle {
    handle: HandleId,
}

type SessionViews = Vec<aimux_devtools::session::SessionView>;
type SessionCalls = Vec<aimux_devtools::session::SessionCall>;

pub(crate) static OPS: &[OpDescriptor] = &[
    OpDescriptor {
        name: "sessionStore.create",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[],
        request_type: TypeRef::of::<SessionStoreCreateParams>(),
        result_type: TypeRef::of::<SessionStoreHandle>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        side_effects: true,
        retry_owner: "none",
        source_symbols: &["aimux_session_store_init", "aimux_session_infer_init"],
    },
    OpDescriptor {
        name: "sessionStore.attach",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::SessionStore],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<()>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        side_effects: true,
        retry_owner: "none",
        source_symbols: &["aimux_devtools::devtools::SessionTracker"],
    },
    OpDescriptor {
        name: "sessionStore.list",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::SessionStore],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<SessionViews>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        side_effects: false,
        retry_owner: "none",
        source_symbols: &["aimux_list_sessions"],
    },
    OpDescriptor {
        name: "sessionStore.calls",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::SessionStore],
        request_type: TypeRef::of::<SessionStoreCallsParams>(),
        result_type: TypeRef::of::<SessionCalls>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        side_effects: false,
        retry_owner: "none",
        source_symbols: &["aimux_session_calls"],
    },
];

pub(crate) fn register(r: &mut Vec<(&'static OpDescriptor, Handler)>) {
    r.push((&OPS[0], Handler::Call(create)));
    r.push((&OPS[1], Handler::Call(attach)));
    r.push((&OPS[2], Handler::Call(list)));
    r.push((&OPS[3], Handler::Call(calls)));
}

fn tracker(target: Target) -> Result<Arc<SessionTracker>, OpsError> {
    match target {
        Target::Handle(Entry::SessionStore(tracker)) => Ok(tracker),
        other => Err(OpsError::Binding(BindingError::InvalidHandle {
            expected: vec![HandleKind::SessionStore],
            actual: match other {
                Target::Global => None,
                Target::Handle(entry) => Some(entry.kind()),
            },
        })),
    }
}

fn create(ctx: Ctx, _target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let request: SessionStoreCreateParams = decode(value)?;
        let tracker = Arc::new(SessionTracker::new(
            Arc::new(SessionStore::new()),
            request.infer,
        ));
        let handle = HandleRegistry::global().insert(ctx.owner, Entry::SessionStore(tracker))?;
        json(SessionStoreHandle { handle })
    })
}

fn attach(ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = decode(value)?;
        let previous = HandleRegistry::global().attach_session(ctx.owner, tracker(target)?);
        drop(previous);
        json(())
    })
}

fn list(_ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = decode(value)?;
        let sessions: SessionViews = tracker(target)?.store().list_sessions();
        json(sessions)
    })
}

fn calls(_ctx: Ctx, target: Target, value: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let request: SessionStoreCallsParams = decode(value)?;
        let calls: SessionCalls = tracker(target)?.store().session_calls(&request.session_id);
        json(calls)
    })
}

//! # aimux-devtools
//!
//! Optional developer-tooling crate for `aimux` (RFC-0051, RFC-0048):
//!
//! - [`devtools`]: zero-global [`Devtools`] coordinator, [`RecorderObserver`], [`SessionTracker`], and [`ActiveSessions`]
//! - [`recording`]: Schema 3 [`recording::Recording`] types, strict validator, [`recording::RingRecorder`], and [`recording::JsonlRecorder`]
//! - [`replay`]: [`replay::ReplaySet`], [`replay::ReplayError`], and live request replay helpers
//! - [`session`]: multi-turn session grouping and prompt-prefix inference
//! - [`trace`]: cache-audit [`trace::TraceMiddleware`], verdict engine, and [`trace::RingTraceStore`]
//! - [`logging`]: `tracing-subscriber` initialization (`init_logging`, `configure_logging`, `auto_init_from_env`)

pub mod devtools;
pub mod logging;
pub mod recording;
pub mod replay;
pub mod session;
pub mod trace;

pub use devtools::{ActiveSessions, Devtools, DevtoolsBuilder, RecorderObserver, SessionTracker};

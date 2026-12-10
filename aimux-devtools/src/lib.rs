//! # aimux-devtools
//!
//! Optional developer-tooling crate for `aimux` (RFC-0051):
//!
//! - [`devtools`]: zero-global [`Devtools`] coordinator, [`RecorderObserver`], [`SessionTracker`], and [`ActiveSessions`]
//! - [`recording`]: schema-2 [`recording::Recording`] types, [`recording::RingRecorder`], and [`recording::JsonlRecorder`]
//! - [`replay`]: offline mock replay and live request replay helpers
//! - [`session`]: multi-turn session grouping and prompt-prefix inference
//! - [`trace`]: cache-audit [`trace::TraceMiddleware`], verdict engine, and [`trace::RingTraceStore`]
//! - [`logging`]: `tracing-subscriber` initialization (`init_logging`, `configure_logging`, `auto_init_from_env`)

mod decision_replay;
pub mod devtools;
pub mod logging;
pub mod recording;
mod recording_observer;
pub mod replay;
mod replay_rebuild;
pub mod session;
pub mod trace;

pub use devtools::{ActiveSessions, Devtools, DevtoolsBuilder, RecorderObserver, SessionTracker};

//! C ABI adapter for the shared aimux-ops dispatch layer.
//!
//! C consumers use the versioned primitives in [`abi`]. Native Node and
//! Python bindings call aimux-ops directly. The generated C header lives at
//! `include/aimux.h`; operation-specific behavior belongs in aimux-ops.

#![allow(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "C callers guarantee pointer validity under the ABI ownership rules"
)]

pub mod abi;

pub use abi::*;

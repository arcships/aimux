pub mod openai_compatible;
pub use openai_compatible::*;

#[cfg(feature = "preset")]
pub mod preset;

//! Ports of the `@ai-sdk/elevenlabs` tests (RFC-0045), one module per
//! upstream test file.

mod error;
#[cfg(feature = "elevenlabs-speech")]
mod speech_model;
#[cfg(feature = "elevenlabs-transcription")]
mod transcription_model;

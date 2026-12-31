//! Tests ported from `@ai-sdk/google-vertex` 5.0.100, one file per upstream test file.

#[cfg(feature = "vertex-anthropic")]
mod anthropic;
mod auth_google_auth_library;
mod cloud_tts_speech_model;
mod edge;
mod embedding_model;
mod gemini_transcription;
mod image_model;
mod language_model;
mod location_validation;
#[cfg(feature = "vertex-maas")]
mod maas;
mod provider;
mod provider_base;
#[cfg(feature = "vertex-maas")]
mod request_rewrite;
mod transcription_model;
mod video_model;
#[cfg(feature = "vertex-maas")]
mod xai;

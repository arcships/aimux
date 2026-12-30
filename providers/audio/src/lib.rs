#[cfg(feature = "assemblyai")]
pub mod assemblyai;
#[cfg(feature = "aws-polly")]
pub mod aws_polly;
#[cfg(any(feature = "cartesia-speech", feature = "cartesia-transcription"))]
pub mod cartesia;
#[cfg(feature = "deepgram")]
pub mod deepgram;
#[cfg(any(feature = "elevenlabs-speech", feature = "elevenlabs-transcription"))]
pub mod elevenlabs;
#[cfg(feature = "gladia")]
pub mod gladia;
#[cfg(feature = "hume")]
pub mod hume;
#[cfg(feature = "lmnt")]
pub mod lmnt;
#[cfg(feature = "revai")]
pub mod revai;

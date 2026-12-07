use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::super::{stream_transcribe, transcribe};
use aimux_provider::download::{Download, DownloadRequest, DownloadedFile};
use aimux_provider::error::AiMuxError;
use aimux_provider::transcription_model::{
    AudioInput, InputAudioFormat, TranscriptionCallOptions, TranscriptionModel,
    TranscriptionResponse, TranscriptionResult, TranscriptionStreamOptions,
};

/// A batch-only model, like Groq's: it defines no `do_stream`.
struct BatchOnly;

#[async_trait]
impl TranscriptionModel for BatchOnly {
    fn provider(&self) -> &str {
        "groq.transcription"
    }
    fn model_id(&self) -> &str {
        "whisper-large-v3"
    }
    async fn do_generate(
        &self,
        _options: &TranscriptionCallOptions,
    ) -> Result<TranscriptionResult, AiMuxError> {
        unreachable!("not called")
    }
}

fn stream_options() -> TranscriptionStreamOptions {
    TranscriptionStreamOptions {
        audio: Box::pin(futures::stream::empty()),
        input_audio_format: InputAudioFormat {
            format_type: "audio/pcm".into(),
            rate: Some(24_000),
        },
        provider_options: None,
        abort_signal: None,
        headers: None,
        include_raw_chunks: false,
        timeout: None,
    }
}

/// `doStream` is optional on `TranscriptionModelV4`
/// (`@ai-sdk/provider@4.0.22 src/transcription-model/v4/transcription-model-v4.ts:44-46`),
/// and `experimental_streamTranscribe` throws `UnsupportedFunctionalityError`
/// with this message when a model has none, before any I/O
/// (`ai@7.0.127 src/transcribe/stream-transcribe.ts:125-138`).
#[tokio::test]
async fn a_model_without_do_stream_cannot_stream() {
    let model = BatchOnly;
    assert!(model.do_stream(stream_options()).is_none());
    let error = stream_transcribe(&model, stream_options())
        .await
        .expect_err("no streaming method");
    match error {
        AiMuxError::UnsupportedFunctionality(message) => assert_eq!(
            message,
            "The groq.transcription model \"whisper-large-v3\" does not support streaming transcription."
        ),
        other => panic!("expected UnsupportedFunctionality, got {other:?}"),
    }
}

/// Records the audio and media type each call receives.
#[derive(Default)]
struct RecordingModel {
    calls: Mutex<Vec<(Vec<u8>, String)>>,
}

#[async_trait]
impl TranscriptionModel for RecordingModel {
    fn provider(&self) -> &str {
        "test"
    }

    fn model_id(&self) -> &str {
        "recording"
    }

    async fn do_generate(
        &self,
        options: &TranscriptionCallOptions,
    ) -> Result<TranscriptionResult, AiMuxError> {
        let AudioInput::Binary(audio) = &options.audio else {
            return Err(AudioInput::url_error());
        };
        self.calls
            .lock()
            .unwrap()
            .push((audio.clone(), options.media_type.clone()));
        Ok(TranscriptionResult {
            words: None,
            text: "hello".into(),
            segments: Vec::new(),
            language: None,
            duration_in_seconds: None,
            warnings: Vec::new(),
            request: None,
            response: TranscriptionResponse::default(),
            provider_metadata: None,
        })
    }
}

fn url_options(
    media_type: Option<&'static str>,
) -> (TranscriptionCallOptions, Arc<Mutex<Vec<String>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut options = TranscriptionCallOptions::new(
        AudioInput::Url("https://cdn.test/a.mp3".into()),
        "audio/wav",
    );
    let recorded = requests.clone();
    options.download = Some(Download::new(move |request: DownloadRequest| {
        recorded.lock().unwrap().push(request.url);
        async move {
            Ok(DownloadedFile {
                data: vec![1, 2, 3],
                media_type: media_type.map(str::to_owned),
            })
        }
    }));
    (options, requests)
}

#[tokio::test]
async fn a_url_is_downloaded_with_the_injected_download_and_sent_as_data() {
    let model = RecordingModel::default();
    let (options, requests) = url_options(Some("audio/mpeg"));
    let result = transcribe(&model, options).await.unwrap();
    assert_eq!(result.text, "hello");
    assert_eq!(*requests.lock().unwrap(), ["https://cdn.test/a.mp3"]);
    assert_eq!(
        *model.calls.lock().unwrap(),
        [(vec![1, 2, 3], "audio/mpeg".to_owned())]
    );
}

#[tokio::test]
async fn a_generic_downloaded_content_type_keeps_the_given_media_type() {
    let model = RecordingModel::default();
    let (options, _) = url_options(Some("application/octet-stream"));
    transcribe(&model, options).await.unwrap();
    assert_eq!(
        *model.calls.lock().unwrap(),
        [(vec![1, 2, 3], "audio/wav".to_owned())]
    );
}

#[tokio::test]
async fn a_downloaded_audio_content_type_is_normalized() {
    let model = RecordingModel::default();
    let (options, _) = url_options(Some("Audio/MPEG; charset=utf-8"));
    transcribe(&model, options).await.unwrap();
    assert_eq!(
        *model.calls.lock().unwrap(),
        [(vec![1, 2, 3], "audio/mpeg".to_owned())]
    );
}

#[tokio::test]
async fn without_a_downloaded_media_type_the_given_one_stays() {
    let model = RecordingModel::default();
    let (options, _) = url_options(None);
    transcribe(&model, options).await.unwrap();
    assert_eq!(
        *model.calls.lock().unwrap(),
        [(vec![1, 2, 3], "audio/wav".to_owned())]
    );
}

/// Without an injected download, the guarded download refuses a
/// loopback URL before the model is called.
#[tokio::test]
async fn the_default_download_is_guarded() {
    let model = RecordingModel::default();
    let options = TranscriptionCallOptions::new(
        AudioInput::Url("http://127.0.0.1:9/a.wav".into()),
        "audio/wav",
    );
    let error = transcribe(&model, options).await.unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, .. }
            if message == "download URL targets a non-public address: 127.0.0.1"),
        "{error:?}"
    );
    assert!(model.calls.lock().unwrap().is_empty());
}

/// One required `Provider` method that this vendor does not offer: returns
/// `NoSuchModel` with the AI SDK `modelType`.
#[doc(hidden)]
#[macro_export]
macro_rules! __unsupported_required_model {
    ($method:ident, $trait:ident, $model_type:literal) => {
        fn $method(
            &self,
            id: &str,
        ) -> ::std::result::Result<
            ::std::sync::Arc<dyn ::aimux_provider::$trait>,
            ::aimux_provider::AiMuxError,
        > {
            ::std::result::Result::Err(::aimux_provider::AiMuxError::no_such_model(id, $model_type))
        }
    };
}

/// Emit `impl Provider for $ty` for a vendor that offers exactly one modality.
///
/// The first argument after the type names the `Provider` method to implement
/// (`language_model`, `embedding_model`, `image_model`, `transcription_model`,
/// `speech_model`, `reranking_model`, `video_model`, `search_model` or `decision_model`); the
/// closure-like tail binds the provider and the model id and evaluates to the
/// (infallible) concrete model. The other required methods return
/// `NoSuchModel`; the other optional ones keep their `None` default.
///
/// Shorthand for [`impl_modality_provider!`] with one entry; see there for
/// examples.
#[macro_export]
macro_rules! impl_single_modality_provider {
    ($ty:ty, $(#[cfg($pred:meta)])? $method:ident, |$p:ident, $id:ident| $build:expr) => {
        $crate::impl_modality_provider!($ty {
            $(#[cfg($pred)])? $method: |$p, $id| $build
        });
    };
}

/// Emit `impl Provider for $ty` for a vendor that offers one or more
/// modalities.
///
/// Each entry names a `Provider` method (`language_model`, `embedding_model`,
/// `image_model`, `transcription_model`, `speech_model`, `reranking_model`,
/// `video_model`, `search_model` or `decision_model`) and a closure-like tail that binds the
/// provider and the model id and evaluates to the (infallible) concrete model.
/// The required methods (`language_model`, `embedding_model`, `image_model`)
/// that are not listed return `NoSuchModel`; the optional ones that are not
/// listed keep their `None` default. A method excluded by its `#[cfg(...)]`
/// has the same behavior as an omitted method.
///
/// ```ignore
/// impl_single_modality_provider!(VllmProvider, language_model, |p, id| p.model(id));
/// impl_single_modality_provider!(SerperProvider, search_model, |p, _id| p.search_model());
/// impl_modality_provider!(ReplicateProvider {
///     image_model: |p, id| p.image(id),
///     #[cfg(feature = "replicate-video")]
///     video_model: |p, id| p.video(id),
/// });
/// ```
#[macro_export]
macro_rules! impl_modality_provider {
    ($ty:ty { $($(#[cfg($pred:meta)])? $method:ident: |$p:ident, $id:ident| $build:expr),+ $(,)? }) => {
        $crate::__modality_provider!(@sort $ty; []; []; []; []; $($method [$($pred)?] |$p, $id| $build;)+);
    };
}

/// Sort the entries of [`impl_modality_provider!`] into the three required
/// slots and the optional list, then emit the impl.
#[doc(hidden)]
#[macro_export]
macro_rules! __modality_provider {
    (@sort $ty:ty; []; [$($e:tt)*]; [$($i:tt)*]; [$($o:tt)*];
        language_model $cfg:tt |$p:ident, $id:ident| $build:expr; $($rest:tt)*) => {
        $crate::__modality_provider!(@sort $ty; [$cfg $p $id $build]; [$($e)*]; [$($i)*]; [$($o)*]; $($rest)*);
    };
    (@sort $ty:ty; [$($l:tt)*]; []; [$($i:tt)*]; [$($o:tt)*];
        embedding_model $cfg:tt |$p:ident, $id:ident| $build:expr; $($rest:tt)*) => {
        $crate::__modality_provider!(@sort $ty; [$($l)*]; [$cfg $p $id $build]; [$($i)*]; [$($o)*]; $($rest)*);
    };
    (@sort $ty:ty; [$($l:tt)*]; [$($e:tt)*]; [];  [$($o:tt)*];
        image_model $cfg:tt |$p:ident, $id:ident| $build:expr; $($rest:tt)*) => {
        $crate::__modality_provider!(@sort $ty; [$($l)*]; [$($e)*]; [$cfg $p $id $build]; [$($o)*]; $($rest)*);
    };
    (@sort $ty:ty; [$($l:tt)*]; [$($e:tt)*]; [$($i:tt)*]; [$($o:tt)*];
        $method:ident $cfg:tt |$p:ident, $id:ident| $build:expr; $($rest:tt)*) => {
        $crate::__modality_provider!(@sort $ty; [$($l)*]; [$($e)*]; [$($i)*]; [$($o)* ($method $cfg $p $id $build)]; $($rest)*);
    };
    (@sort $ty:ty; [$($l:tt)*]; [$($e:tt)*]; [$($i:tt)*];
        [$(($method:ident [$($pred:meta)?] $p:ident $id:ident $build:expr))*];) => {
        impl ::aimux_provider::Provider for $ty {
            $crate::__required_model!(language_model, LanguageModel, "languageModel", [$($l)*]);
            $crate::__required_model!(embedding_model, EmbeddingModel, "embeddingModel", [$($e)*]);
            $crate::__required_model!(image_model, ImageModel, "imageModel", [$($i)*]);
            $(
                $(#[cfg($pred)])?
                $crate::__optional_model!($method, |$p, $id| $build);
            )*
        }
    };
}

/// One required `Provider` method: returning a concrete model when the slot
/// holds one, `NoSuchModel` otherwise (see [`impl_modality_provider!`]).
#[doc(hidden)]
#[macro_export]
macro_rules! __required_model {
    ($method:ident, $trait:ident, $model_type:literal, []) => {
        $crate::__unsupported_required_model!($method, $trait, $model_type);
    };
    ($method:ident, $trait:ident, $model_type:literal, [[$($pred:meta)?] $p:ident $id:ident $build:expr]) => {
        $(
            #[cfg(not($pred))]
            $crate::__unsupported_required_model!($method, $trait, $model_type);
        )?
        $(#[cfg($pred)])?
        fn $method(
            &self,
            $id: &str,
        ) -> ::std::result::Result<
            ::std::sync::Arc<dyn ::aimux_provider::$trait>,
            ::aimux_provider::AiMuxError,
        > {
            let $p = self;
            ::std::result::Result::Ok(::std::sync::Arc::new($build))
        }
    };
}

/// One optional `Provider` method returning a concrete model (see
/// [`impl_modality_provider!`]).
#[doc(hidden)]
#[macro_export]
macro_rules! __optional_model {
    (transcription_model, |$p:ident, $id:ident| $build:expr) => {
        $crate::__optional_model!(@emit transcription_model, TranscriptionModel, |$p, $id| $build);
    };
    (speech_model, |$p:ident, $id:ident| $build:expr) => {
        $crate::__optional_model!(@emit speech_model, SpeechModel, |$p, $id| $build);
    };
    (reranking_model, |$p:ident, $id:ident| $build:expr) => {
        $crate::__optional_model!(@emit reranking_model, RerankingModel, |$p, $id| $build);
    };
    (decision_model, |$p:ident, $id:ident| $build:expr) => {
        $crate::__optional_model!(@emit decision_model, DecisionModel, |$p, $id| $build);
    };
    (video_model, |$p:ident, $id:ident| $build:expr) => {
        $crate::__optional_model!(@emit video_model, VideoModel, |$p, $id| $build);
    };
    (search_model, |$p:ident, $id:ident| $build:expr) => {
        $crate::__optional_model!(@emit search_model, SearchModel, |$p, $id| $build);
    };
    (@emit $method:ident, $trait:ident, |$p:ident, $id:ident| $build:expr) => {
        fn $method(
            &self,
            $id: &str,
        ) -> ::std::option::Option<
            ::std::result::Result<
                ::std::sync::Arc<dyn ::aimux_provider::$trait>,
                ::aimux_provider::AiMuxError,
            >,
        > {
            let $p = self;
            ::std::option::Option::Some(::std::result::Result::Ok(::std::sync::Arc::new($build)))
        }
    };
}

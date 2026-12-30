#[cfg(feature = "black-forest-labs")]
pub mod black_forest_labs;
#[cfg(any(feature = "bytedance-image", feature = "bytedance-video"))]
pub mod bytedance;
#[cfg(any(
    feature = "fal-image",
    feature = "fal-video",
    feature = "fal-transcription"
))]
pub mod fal;
#[cfg(feature = "klingai")]
pub mod klingai;
#[cfg(feature = "luma")]
pub mod luma;
#[cfg(any(feature = "minimax-image", feature = "minimax-video"))]
pub mod minimax;
#[cfg(any(feature = "prodia-image", feature = "prodia-video"))]
pub mod prodia;
#[cfg(feature = "recraft")]
pub mod recraft;
#[cfg(any(feature = "replicate-image", feature = "replicate-video"))]
pub mod replicate;
#[cfg(feature = "runwayml")]
pub mod runwayml;
#[cfg(feature = "stability")]
pub mod stability;

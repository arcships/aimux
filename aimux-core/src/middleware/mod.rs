mod wrap_image_model;
mod wrap_language_model;

pub use wrap_image_model::wrap_image_model;
pub use wrap_language_model::wrap_language_model;

#[cfg(test)]
mod tests;

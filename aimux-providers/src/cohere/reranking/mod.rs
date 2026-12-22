//! `src/reranking/` of `@ai-sdk/cohere`.

mod reranking_api;
mod reranking_model;
mod reranking_model_options;

#[cfg(test)]
mod tests;

pub use reranking_model::CohereRerankingModel;

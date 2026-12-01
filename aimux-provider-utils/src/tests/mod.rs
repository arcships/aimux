//! Ported upstream `@ai-sdk/provider-utils` tests, one file per upstream
//! `.test.ts` (RFC-0044 L6).

mod convert_image_model_file_to_data_uri;
mod convert_inline_file_data_to_uint8_array;
mod create_provider_stream_error;
mod create_tool_name_mapping;
mod diagnostic_scope;
mod download_guard;
mod extract_lines;
mod fetch;
mod fetch_observer;
mod fetch_untrusted_url;
mod http;
mod is_valid_hostname_part;
mod map_reasoning_to_provider;
mod model_catalogue;
mod parse_provider_options;
mod provider_headers;
mod redaction;
mod resolve_provider_reference;
mod strip_file_extension;
mod tool_result_to_content;
mod uint8_utils;

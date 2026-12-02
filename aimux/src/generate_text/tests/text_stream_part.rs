use super::super::text_stream_part::{
    StreamPartPayload, split_stream_part_payload, widen_stream_part,
};
use aimux_provider::result::{LanguageModelFile, RawToolApprovalRequest};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::tool::RawToolCall;

#[test]
fn split_payload_separates_the_payload_variants() {
    let call = RawToolCall {
        tool_call_id: "call-1".into(),
        tool_name: "search".into(),
        input: "{}".into(),
        provider_executed: None,
        dynamic: None,
        provider_metadata: None,
    };
    assert!(matches!(
        split_stream_part_payload(StreamPart::<_>::ToolCall(call)),
        StreamPartPayload::ToolCall(call) if call.tool_call_id == "call-1"
    ));
    let delta: StreamPart = StreamPart::TextDelta {
        id: "t".into(),
        delta: "hi".into(),
        provider_metadata: None,
    };
    let StreamPartPayload::Other(other) = split_stream_part_payload(delta) else {
        panic!("a text delta carries no payload");
    };
    assert!(matches!(
        widen_stream_part::<RawToolCall, RawToolApprovalRequest, LanguageModelFile>(other),
        StreamPart::TextDelta { id, delta, provider_metadata: None } if id == "t" && delta == "hi"
    ));
}

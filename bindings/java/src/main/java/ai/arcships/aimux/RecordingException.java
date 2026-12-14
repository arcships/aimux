package ai.arcships.aimux;

import ai.arcships.aimux.types.ErrorEnvelope;

import com.fasterxml.jackson.databind.JsonNode;

/** Recording domain errors from the RFC-0039 envelope. */
public abstract class RecordingException extends NativeException {
    RecordingException(ErrorEnvelope envelope) { super(envelope); }
    static RecordingException decode(ErrorEnvelope envelope) {
        switch (envelope.getError().path("name").asText()) {
            case "Init": return new Init(envelope);
            case "OpenFile": return new OpenFile(envelope);
            case "Spawn": return new Spawn(envelope);
            case "WriterGone": return new WriterGone(envelope);
            case "FlushTimeout": return new FlushTimeout(envelope);
            case "Write": return new Write(envelope);
            case "UnsupportedRecordingSchema": return new UnsupportedRecordingSchema(envelope);
            case "InvalidFixture": return new InvalidFixture(envelope);
            case "ReplayNotPossible": return new ReplayNotPossible(envelope);
            case "OfflineConstructionUnavailable": return new OfflineConstructionUnavailable(envelope);
            case "ReplayMiss": return new ReplayMiss(envelope);
            case "ReplayAmbiguous": return new ReplayAmbiguous(envelope);
            case "ReplayOutOfOrder": return new ReplayOutOfOrder(envelope);
            case "ReplayUnusedExchange": return new ReplayUnusedExchange(envelope);
            case "ReplayCancelled": return new ReplayCancelled(envelope);
            case "ReplayResourceLimit": return new ReplayResourceLimit(envelope);
            case "ReplayBeyondRecording": return new ReplayBeyondRecording(envelope);
            default: return new Unknown(envelope);
        }
    }

    public static final class Init extends RecordingException {
        Init(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class OpenFile extends RecordingException {
        OpenFile(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class Spawn extends RecordingException {
        Spawn(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class WriterGone extends RecordingException {
        WriterGone(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class FlushTimeout extends RecordingException {
        FlushTimeout(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class Write extends RecordingException {
        Write(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class UnsupportedRecordingSchema extends RecordingException {
        UnsupportedRecordingSchema(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class InvalidFixture extends RecordingException {
        InvalidFixture(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayNotPossible extends RecordingException {
        ReplayNotPossible(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class OfflineConstructionUnavailable extends RecordingException {
        OfflineConstructionUnavailable(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayMiss extends RecordingException {
        ReplayMiss(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayAmbiguous extends RecordingException {
        ReplayAmbiguous(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayOutOfOrder extends RecordingException {
        ReplayOutOfOrder(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayUnusedExchange extends RecordingException {
        ReplayUnusedExchange(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayCancelled extends RecordingException {
        ReplayCancelled(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayResourceLimit extends RecordingException {
        ReplayResourceLimit(ErrorEnvelope envelope) { super(envelope); }
    }
    public static final class ReplayBeyondRecording extends RecordingException {
        ReplayBeyondRecording(ErrorEnvelope envelope) { super(envelope); }
    }
    /** An unrecognized variant, retaining its complete envelope. */
    public static final class Unknown extends RecordingException {
        Unknown(ErrorEnvelope envelope) { super(envelope); }
    }
}

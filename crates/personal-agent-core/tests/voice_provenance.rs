#![cfg(feature = "voice")]

use personal_agent_core::voice_provenance::{
    FinalSpeechSegment, OriginalRetention, ProvenanceError, RecognitionStage, SpeechRecognition,
    SpeechSource, UserInputPart, VoiceModality, effective_turn_text,
};

fn recognized(id: &str, modality: VoiceModality, source: SpeechSource) -> SpeechRecognition {
    SpeechRecognition {
        utterance_id: id.into(),
        modality,
        source,
        provider: None,
        model: None,
        requested_language: None,
        detected_language: None,
        confidence: None,
        stage: RecognitionStage::Final,
    }
}

#[test]
fn dictation_and_call_consumers_preserve_exact_source_and_edits() {
    for (modality, source) in [
        (VoiceModality::Dictation, SpeechSource::LocalVoice),
        (VoiceModality::LiveCall, SpeechSource::LiveRealtime),
    ] {
        let mut facts = recognized("fixture-utterance", modality, source);
        facts.provider = Some("fixture-stt".into());
        facts.model = Some("fixture-model".into());
        facts.requested_language = Some("zh-CN".into());
        facts.detected_language = None;
        facts.confidence = Some(0.25);
        let original = " 在 Mayah 运行 `render --frame 17`，路径 /show/v02  ";
        let corrected = " 在 Maya 运行 `render --frame 17`，路径 /show/v02  ";
        let mut speech =
            FinalSpeechSegment::capture(facts.clone(), original.into(), OriginalRetention::Retain)
                .unwrap();
        assert!(speech.recognition() == &facts);
        assert_eq!(speech.original_text(), Some(original));
        assert_eq!(speech.effective_text(), original);
        assert_eq!(speech.edit_revision(), 0);
        speech.apply_user_edit(corrected.into());
        speech.apply_user_edit(corrected.into());
        assert_eq!(speech.edit_revision(), 1);
        assert_eq!(speech.original_text(), Some(original));
        assert_eq!(speech.effective_text(), corrected);
        speech.apply_user_edit(original.into());
        assert_eq!(speech.edit_revision(), 2);
        assert_eq!(speech.effective_text(), original);
    }
}

#[test]
fn typed_text_and_multiple_speech_segments_remain_distinct() {
    let first = FinalSpeechSegment::capture(
        recognized("a", VoiceModality::Dictation, SpeechSource::CloudStt),
        "Newk".into(),
        OriginalRetention::Retain,
    )
    .unwrap();
    let second = FinalSpeechSegment::capture(
        recognized("b", VoiceModality::Dictation, SpeechSource::Unknown),
        "花费 0.12，路径 /shot/001; rm -test".into(),
        OriginalRetention::DoNotRetain,
    )
    .unwrap();
    let input = [
        UserInputPart::Typed("不要改动 'Newk'，打开 ".into()),
        UserInputPart::Speech(first),
        UserInputPart::Typed("；".into()),
        UserInputPart::Speech(second),
    ];
    assert_eq!(
        effective_turn_text(&input).unwrap(),
        "不要改动 'Newk'，打开 Newk；花费 0.12，路径 /shot/001; rm -test"
    );
    assert!(matches!(&input[0], UserInputPart::Typed(_)));
    let UserInputPart::Speech(second) = &input[3] else {
        panic!("speech segment missing")
    };
    assert_eq!(second.recognition().source, SpeechSource::Unknown);
    assert!(second.recognition().provider.is_none());
    assert!(second.recognition().model.is_none());
    assert!(second.recognition().detected_language.is_none());
    assert!(second.recognition().confidence.is_none());
    assert_eq!(second.original_text(), None);
}

#[test]
fn explicit_retention_and_erasure_never_reconstruct_original() {
    for retention in [OriginalRetention::DoNotRetain, OriginalRetention::Retain] {
        let mut speech = FinalSpeechSegment::capture(
            recognized("fixture", VoiceModality::Dictation, SpeechSource::WebSpeech),
            "cue mesh".into(),
            retention,
        )
        .unwrap();
        if retention == OriginalRetention::DoNotRetain {
            assert_eq!(speech.original_text(), None);
        }
        speech.apply_user_edit("CueMesh".into());
        speech.forget_original();
        assert_eq!(speech.original_text(), None);
        assert_eq!(speech.effective_text(), "CueMesh");
        speech.apply_user_edit("cue mesh".into());
        assert_eq!(speech.original_text(), None);
        assert_eq!(speech.edit_revision(), 2);
    }
}

#[test]
fn interim_empty_and_duplicate_finals_do_not_form_a_valid_turn() {
    let mut input = recognized(
        "fixture",
        VoiceModality::LiveCall,
        SpeechSource::LiveRealtime,
    );
    input.stage = RecognitionStage::Interim;
    assert!(matches!(
        FinalSpeechSegment::capture(input.clone(), "partial".into(), OriginalRetention::Retain),
        Err(ProvenanceError::InterimRecognition)
    ));
    input.stage = RecognitionStage::Final;
    assert!(matches!(
        FinalSpeechSegment::capture(input.clone(), "  ".into(), OriginalRetention::Retain),
        Err(ProvenanceError::EmptyRecognition)
    ));
    let final_segment =
        FinalSpeechSegment::capture(input.clone(), "hello".into(), OriginalRetention::Retain)
            .unwrap();
    assert!(matches!(
        effective_turn_text(&[
            UserInputPart::Speech(final_segment.clone()),
            UserInputPart::Speech(final_segment)
        ]),
        Err(ProvenanceError::DuplicateUtterance)
    ));
    input.utterance_id = " ".into();
    assert!(matches!(
        FinalSpeechSegment::capture(input, "hello".into(), OriginalRetention::Retain),
        Err(ProvenanceError::MissingUtteranceId)
    ));
}

#[test]
fn confidence_is_optional_and_only_accepts_provider_reported_valid_values() {
    let mut input = recognized("fixture", VoiceModality::Dictation, SpeechSource::CloudStt);
    for confidence in [None, Some(0.0), Some(0.1), Some(1.0)] {
        input.confidence = confidence;
        let speech = FinalSpeechSegment::capture(
            input.clone(),
            "model".into(),
            OriginalRetention::DoNotRetain,
        )
        .unwrap();
        assert_eq!(speech.recognition().confidence, confidence);
    }
    for confidence in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
        input.confidence = Some(confidence);
        assert!(matches!(
            FinalSpeechSegment::capture(
                input.clone(),
                "model".into(),
                OriginalRetention::DoNotRetain
            ),
            Err(ProvenanceError::InvalidConfidence)
        ));
    }
}

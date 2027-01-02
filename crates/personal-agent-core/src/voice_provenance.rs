//! Typed, in-memory provenance for final user speech. No transport, persistence,
//! correction inference, audio recording, or authorization is provided here.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VoiceModality {
    Dictation,
    LiveCall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeechSource {
    LocalVoice,
    CloudStt,
    WebSpeech,
    LiveRealtime,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecognitionStage {
    Interim,
    Final,
}

/// Caller-supplied facts only. The utterance ID is scoped to the existing
/// conversation/turn owner. No identity, locale, or model is inferred here.
/// Intentionally not Debug: this metadata can include private identifiers.
#[derive(Clone, PartialEq)]
pub struct SpeechRecognition {
    pub utterance_id: String,
    pub modality: VoiceModality,
    pub source: SpeechSource,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub requested_language: Option<String>,
    pub detected_language: Option<String>,
    pub confidence: Option<f32>,
    pub stage: RecognitionStage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OriginalRetention {
    DoNotRetain,
    Retain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProvenanceError {
    InterimRecognition,
    MissingUtteranceId,
    EmptyRecognition,
    InvalidConfidence,
    DuplicateUtterance,
}

/// Holds only one recognized segment, not a copy of the entire composed turn.
/// Original data is optional; `effective_text` is the ordinary user input.
/// Never Debug-print transcript data or automatically apply corrections.
#[derive(Clone, PartialEq)]
pub struct FinalSpeechSegment {
    recognition: SpeechRecognition,
    original_text: Option<String>,
    effective_text: String,
    edit_revision: u64,
}

impl FinalSpeechSegment {
    /// Accept provider-original final text *before* any glossary or normalization.
    /// Retention must be chosen explicitly by the caller's existing policy.
    pub fn capture(
        recognition: SpeechRecognition,
        provider_text: String,
        retention: OriginalRetention,
    ) -> Result<Self, ProvenanceError> {
        if recognition.stage != RecognitionStage::Final {
            return Err(ProvenanceError::InterimRecognition);
        }
        if recognition.utterance_id.trim().is_empty() {
            return Err(ProvenanceError::MissingUtteranceId);
        }
        if provider_text.trim().is_empty() {
            return Err(ProvenanceError::EmptyRecognition);
        }
        if recognition
            .confidence
            .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            return Err(ProvenanceError::InvalidConfidence);
        }
        Ok(Self {
            recognition,
            original_text: (retention == OriginalRetention::Retain).then(|| provider_text.clone()),
            effective_text: provider_text,
            edit_revision: 0,
        })
    }

    pub fn recognition(&self) -> &SpeechRecognition {
        &self.recognition
    }

    pub fn original_text(&self) -> Option<&str> {
        self.original_text.as_deref()
    }

    pub fn effective_text(&self) -> &str {
        &self.effective_text
    }

    pub fn edit_revision(&self) -> u64 {
        self.edit_revision
    }

    /// Call only for an explicit user edit or individually confirmed suggestion.
    /// Never replace text automatically on recognition or during runtime dispatch.
    pub fn apply_user_edit(&mut self, text: String) {
        if self.effective_text != text {
            self.effective_text = text;
            self.edit_revision += 1;
        }
    }

    /// Forget the optional duplicate of the original ASR data irreversibly in
    /// this projection. The effective user message is governed separately by
    /// the existing conversation retention/deletion policy.
    pub fn forget_original(&mut self) {
        self.original_text = None;
    }
}

/// Ordered parts of one existing conversation draft. Explicit typed text is
/// distinct from speech and must never receive automatic phonetic correction.
#[derive(Clone, PartialEq)]
pub enum UserInputPart {
    Typed(String),
    Speech(FinalSpeechSegment),
}

/// Assemble exactly the user-approved effective text. Separators are explicit
/// parts supplied by the composer; no normalization or automatic rewriting.
/// A repeated final utterance within this draft is rejected, not executed twice.
/// Cross-turn deduplication and submission receipts remain CueMesh's job.
pub fn effective_turn_text(parts: &[UserInputPart]) -> Result<String, ProvenanceError> {
    let mut seen = std::collections::HashSet::new();
    let mut text = String::new();
    for part in parts {
        match part {
            UserInputPart::Typed(typed) => text.push_str(typed),
            UserInputPart::Speech(speech) => {
                if !seen.insert(speech.recognition().utterance_id.as_str()) {
                    return Err(ProvenanceError::DuplicateUtterance);
                }
                text.push_str(speech.effective_text());
            }
        }
    }
    Ok(text)
}

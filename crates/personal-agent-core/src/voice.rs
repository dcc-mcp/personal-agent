//! Surface-neutral voice hygiene, audio conditioning, custom instructions,
//! session-window tracking, and live-call rejection contracts.
//!
//! Shared by independent client surfaces (`DCC Buddy Desktop`, `dcc-skydive`,
//! and headless personal-agent consumers) without adding external dependencies
//! or duplicating CueMesh authority.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// Maximum byte budget for user-authored Custom Instructions (32 KiB, aligned
/// with Skydive and ChatGPT/Codex Custom Instructions layer limits).
pub const MAX_CUSTOM_INSTRUCTIONS_BYTES: usize = 32_768;

/// Script distribution of a voice transcript for detecting Whisper/Realtime
/// language-drift hallucinations on silence or remote microphone noise.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TranscriptScript {
    pub cjk: usize,
    pub latin: usize,
    pub unexpected: usize,
    pub total_letters: usize,
    pub dominant: &'static str,
    pub unexpected_script: Option<&'static str>,
}

impl TranscriptScript {
    /// True when unexpected scripts (e.g. Devanagari, Arabic, Cyrillic, Thai)
    /// represent a meaningful portion of alphabetic characters.
    pub fn is_likely_drift(&self) -> bool {
        self.unexpected >= 2
            && (self.unexpected * 5 >= self.total_letters.max(1) || self.unexpected >= 4)
    }

    /// True when the transcript contains ONLY non-CJK/non-Latin foreign drift
    /// (zero CJK and zero Latin letters), safe to drop silently when the caller
    /// expects CJK/Latin speech.
    pub fn is_pure_foreign_drift(&self) -> bool {
        self.is_likely_drift() && self.cjk == 0 && self.latin == 0
    }

    /// Language-aware drift check: returns `true` only when the transcript is
    /// pure foreign-script drift AND the caller's requested ASR language expects
    /// CJK or Latin scripts (or no language was specified). Valid transcripts in
    /// explicitly requested Cyrillic/Arabic/Devanagari/Thai/Greek/Hebrew/etc.
    /// languages are preserved.
    pub fn is_unexpected_script_for_language(&self, language: Option<&str>) -> bool {
        if !self.is_pure_foreign_drift() {
            return false;
        }
        let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        let primary = lang
            .split(['-', '_'])
            .next()
            .unwrap_or(lang)
            .to_ascii_lowercase();
        matches!(
            primary.as_str(),
            "zh" | "en"
                | "ja"
                | "ko"
                | "fr"
                | "de"
                | "es"
                | "it"
                | "pt"
                | "nl"
                | "vi"
                | "id"
                | "ms"
                | "tr"
                | "pl"
                | "sv"
                | "no"
                | "nb"
                | "nn"
                | "da"
                | "fi"
                | "cs"
                | "sk"
                | "ro"
                | "hu"
                | "tl"
        )
    }
}

fn unexpected_script_name(cp: u32) -> Option<&'static str> {
    match cp {
        0x0900..=0x097F => Some("devanagari"),
        0x0600..=0x06FF | 0x0750..=0x077F => Some("arabic"),
        0x0400..=0x052F => Some("cyrillic"),
        0x0E00..=0x0E7F => Some("thai"),
        0x0590..=0x05FF => Some("hebrew"),
        0x0370..=0x03FF => Some("greek"),
        _ => None,
    }
}

/// Classify the writing-system mix of an ASR transcript.
pub fn classify_script(text: &str) -> TranscriptScript {
    let mut cjk = 0usize;
    let mut latin = 0usize;
    let mut unexpected = 0usize;
    let mut first_unexpected: Option<&'static str> = None;

    for ch in text.chars() {
        let cp = ch as u32;
        if (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0x3040..=0x30FF).contains(&cp)
            || (0xFF66..=0xFF9F).contains(&cp)
            || (0xAC00..=0xD7AF).contains(&cp)
            || (0x1100..=0x11FF).contains(&cp)
        {
            cjk += 1;
        } else if ch.is_ascii_alphabetic()
            || (0x00C0..=0x024F).contains(&cp)
            || (0x1E00..=0x1EFF).contains(&cp)
            || (0xFF21..=0xFF3A).contains(&cp)
            || (0xFF41..=0xFF5A).contains(&cp)
        {
            latin += 1;
        } else if ch.is_alphabetic() {
            unexpected += 1;
            if first_unexpected.is_none() {
                first_unexpected = unexpected_script_name(cp).or(Some("other"));
            }
        }
    }

    let total_letters = cjk + latin + unexpected;
    let dominant = if total_letters == 0 {
        "none"
    } else if unexpected > cjk && unexpected > latin {
        first_unexpected.unwrap_or("other")
    } else if cjk > 0 && latin > 0 {
        "mixed"
    } else if cjk > 0 {
        "zh"
    } else {
        "en"
    };

    TranscriptScript {
        cjk,
        latin,
        unexpected,
        total_letters,
        dominant,
        unexpected_script: first_unexpected,
    }
}

/// Pure single-token acoustic filler syllables ("呃", "嗯", "啊", "uh", "um")
/// that should never trigger an agent run or disturb an active task.
pub fn is_breath_filler(text: &str) -> bool {
    let trimmed = text
        .trim()
        .trim_matches(['。', '，', ',', '.', '！', '!', '？', '?', '…', ' ']);
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "" | "呃" | "嗯" | "啊" | "哦" | "额" | "唔" | "uh" | "um" | "hmm" | "hm"
    )
}

/// Isolated 1-token fragments caused by aggressive VAD splitting during an
/// active task (e.g. "不是", "gcc", "ok") that should be ignored rather than
/// cancelling or colliding with the running task.
pub fn is_isolated_fragment(text: &str) -> bool {
    let trimmed = text
        .trim()
        .trim_matches(['。', '，', ',', '.', '！', '!', '？', '?', '…', ' ']);
    if is_breath_filler(trimmed) {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "不是" | "不对" | "错了" | "对" | "是的" | "no" | "nope" | "gcc" | "ggg" | "ok" | "okay"
    )
}

/// Detect mid-turn user corrections (e.g. "是DCC-MCP啊", "不是，是...", "改成...",
/// "I meant...") that should steer/amend an active task rather than queuing a
/// duplicate copy behind the wrong search.
pub fn is_correction_utterance(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || is_isolated_fragment(trimmed) {
        return false;
    }
    let lower = trimmed.to_lowercase();
    [
        "是dcc-mcp",
        "不是，是",
        "不是,是",
        "不对，",
        "错了，",
        "我说的是",
        "我让你",
        "改成",
        "i meant ",
        "actually it's ",
        "no, it's ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix) || lower.contains(prefix))
}

fn replace_ascii_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || !needle.is_ascii() {
        return haystack.to_owned();
    }
    let lower = haystack.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut last = 0usize;
    let bytes = haystack.as_bytes();
    while let Some(rel) = lower[last..].find(&needle_lower) {
        let start = last + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            out.push_str(&haystack[last..start]);
            out.push_str(replacement);
            last = end;
        } else {
            out.push_str(&haystack[last..end]);
            last = end;
        }
    }
    out.push_str(&haystack[last..]);
    out
}

/// Normalize recurring ASR phonetic/spacing drift for DCC and developer terms
/// (e.g. `"打开bl ender"` -> `"打开Blender"`, `"搜索ggg mcp"` -> `"搜索DCC-MCP"`).
pub fn normalize_asr_transcript(raw: &str) -> String {
    let mut out = raw.trim().to_owned();
    if out.is_empty() {
        return out;
    }
    for (pat, rep) in [
        ("bl ender", "Blender"),
        ("b lender", "Blender"),
        ("ble nder", "Blender"),
        ("ggg mcp", "DCC-MCP"),
        ("gcc mcp", "DCC-MCP"),
        ("dcc mcp", "DCC-MCP"),
        ("dc mcp", "DCC-MCP"),
        ("gggmcp", "DCC-MCP"),
        ("gccmcp", "DCC-MCP"),
        ("dcmcp", "DCC-MCP"),
        ("git hub", "GitHub"),
        ("guide kit", "GuideKit"),
        ("cue mesh", "CueMesh"),
        ("sky dive", "Skydive"),
    ] {
        out = replace_ascii_case_insensitive(&out, pat, rep);
    }
    if out.contains("水小球")
        && (out.contains("创建")
            || out.contains("新建")
            || out.contains("生成")
            || out.contains("加")
            || out.contains("个"))
    {
        out = out.replace("水小球", "小球");
    }
    out
}

/// Truncate UTF-8 text cleanly on a character boundary so it never exceeds
/// `max_bytes`.
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end().to_owned()
}

fn default_custom_instructions_path() -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Some(
            PathBuf::from(local)
                .join("DccBuddy")
                .join("Voice")
                .join("custom-instructions.txt"),
        );
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("dcc-buddy")
            .join("custom-instructions.txt")
    })
}

fn read_bounded_utf8_file(path: &std::path::Path, max_bytes: usize) -> std::io::Result<String> {
    let file = std::fs::File::open(path)?;
    // Read up to max_bytes + 4 so a multi-byte UTF-8 char straddling the limit
    // is decoded cleanly without reading unboundedly large files into memory.
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    file.take(max_bytes.saturating_add(4) as u64)
        .read_to_end(&mut buf)?;
    let valid = match std::str::from_utf8(&buf) {
        Ok(s) => s,
        Err(err) => {
            if err.error_len().is_none() {
                // Truncated mid-character at the bounded read cutoff: keep valid prefix.
                std::str::from_utf8(&buf[..err.valid_up_to()]).unwrap_or("")
            } else {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, err));
            }
        }
    };
    Ok(truncate_utf8_bytes(valid, max_bytes))
}

/// Load optional user Custom Instructions (bounded to 32 KiB and mtime-cached)
/// from `DCC_BUDDY_CUSTOM_INSTRUCTIONS` or the local user profile file.
/// Works uniformly across Codex, Claude, Antigravity, Gemini, and other runtimes.
pub fn load_custom_instructions() -> Option<String> {
    if let Ok(raw) = std::env::var("DCC_BUDDY_CUSTOM_INSTRUCTIONS") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(truncate_utf8_bytes(trimmed, MAX_CUSTOM_INSTRUCTIONS_BYTES));
        }
    }
    let path = default_custom_instructions_path()?;
    let mtime = std::fs::metadata(&path).ok()?.modified().ok();
    type CacheEntry = (PathBuf, Option<SystemTime>, Option<String>);
    static CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
    let mutex = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = mutex.lock()
        && let Some((cached_path, cached_mtime, cached_val)) = guard.as_ref()
        && cached_path == &path
        && cached_mtime == &mtime
    {
        return cached_val.clone();
    }
    // Never cache transient read failures (e.g. PermissionDenied) as unchanged empty content.
    let raw = read_bounded_utf8_file(&path, MAX_CUSTOM_INSTRUCTIONS_BYTES).ok()?;
    let trimmed = raw.trim();
    let loaded = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    if let Ok(mut guard) = mutex.lock() {
        *guard = Some((path, mtime, loaded.clone()));
    }
    loaded
}

/// Format optional user Custom Instructions for one-time session Opening.
pub fn format_custom_instructions_block() -> Option<String> {
    load_custom_instructions().map(|text| format!("User's custom instructions:\n{text}"))
}

/// Canonical classification of CueMesh `live.transcript.rejected` and live
/// option error codes so every surface renders actionable feedback instead of a
/// vague generic error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveRejectionKind {
    UnsupportedModel,
    UnsupportedEffort,
    ModelRevisionConflict,
    ModelUnavailable,
    TaskConflict,
    TargetChanged,
    SessionExpired,
    PermissionDenied,
    RateLimited,
    Unknown,
}

impl LiveRejectionKind {
    pub fn from_code(code: &str) -> Self {
        match code.trim() {
            "unsupported_model" | "invalid_model" => Self::UnsupportedModel,
            "unsupported_effort" | "invalid_effort" => Self::UnsupportedEffort,
            "model_revision_conflict" => Self::ModelRevisionConflict,
            "model_unavailable" | "model_catalog_unavailable" => Self::ModelUnavailable,
            "task_conflict" | "call_in_progress" => Self::TaskConflict,
            "dcc_target_changed" | "instance_unavailable" => Self::TargetChanged,
            "not_found" => Self::SessionExpired,
            "forbidden" | "auth_required" => Self::PermissionDenied,
            "rate_limited" => Self::RateLimited,
            _ => Self::Unknown,
        }
    }

    /// True when retrying the same request without the `effort` field can
    /// recover cleanly (e.g. switching from a model supporting `low` to one
    /// that only advertises `none` / `high`).
    pub fn retry_without_effort(self) -> bool {
        matches!(self, Self::UnsupportedEffort)
    }
}

/// Select the lowest-latency supported reasoning effort for a live voice turn
/// (`none` -> `minimal` -> `low` -> model default).
pub fn select_fast_live_effort<'a>(
    supported: &[&'a str],
    default_effort: Option<&'a str>,
) -> Option<&'a str> {
    for fast in ["none", "minimal", "low"] {
        if supported.iter().any(|s| s.eq_ignore_ascii_case(fast)) {
            return Some(fast);
        }
    }
    default_effort.filter(|d| supported.iter().any(|s| s.eq_ignore_ascii_case(d)))
}

/// Bounded context-window tracker implementing Skydive-style session-once
/// Opening + N-turn rollover across all runtimes (Codex, Claude, Antigravity).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionWindowTracker {
    turn_limit: u32,
    turns_used: u32,
}

impl SessionWindowTracker {
    pub fn new(turn_limit: u32) -> Self {
        Self {
            turn_limit: turn_limit.max(1),
            turns_used: 0,
        }
    }

    /// True when the next turn must include the one-time protocol Opening.
    pub fn needs_opening(&self) -> bool {
        self.turns_used == 0
    }

    /// True when the current stateful window has reached its turn budget and
    /// should roll over to a fresh session with a concise checkpoint.
    pub fn should_rollover(&self) -> bool {
        self.turns_used >= self.turn_limit
    }

    /// Record one completed turn in the active window.
    pub fn record_turn(&mut self) -> u32 {
        self.turns_used = self.turns_used.saturating_add(1);
        self.turns_used
    }

    /// Reset after rotating to a fresh session window.
    pub fn reset(&mut self) {
        self.turns_used = 0;
    }

    pub fn turns_used(&self) -> u32 {
        self.turns_used
    }
}

/// Zero-dependency speech frame conditioner (noise gate + smooth AGC + soft
/// tanh limiter) for 20 ms `f32` PCM frames. Silences quiet remote/RDP mic hum
/// to suppress Whisper hallucinations while lifting quiet speech cleanly.
#[derive(Clone, Debug)]
pub struct VoiceAudioConditioner {
    agc_gain: f32,
    gate_hangover_frames: u8,
}

impl Default for VoiceAudioConditioner {
    fn default() -> Self {
        Self {
            agc_gain: 1.0,
            gate_hangover_frames: 0,
        }
    }
}

impl VoiceAudioConditioner {
    /// Condition a single ~20 ms speech frame in-place.
    pub fn condition_frame(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
        let frame_rms = (sum_sq / samples.len() as f32).sqrt();

        const GATE_OPEN_RMS: f32 = 0.0022;
        const GATE_HANGOVER: u8 = 12; // ~240 ms @ 20 ms frames
        const TARGET_RMS: f32 = 0.075;
        const MIN_GAIN: f32 = 1.0;
        const MAX_GAIN: f32 = 5.0;

        if frame_rms >= GATE_OPEN_RMS {
            self.gate_hangover_frames = GATE_HANGOVER;
        } else if self.gate_hangover_frames > 0 {
            self.gate_hangover_frames -= 1;
        } else {
            samples.fill(0.0);
            self.agc_gain += (1.0 - self.agc_gain) * 0.05;
            return;
        }

        if frame_rms > 0.0035 {
            let desired = (TARGET_RMS / frame_rms).clamp(MIN_GAIN, MAX_GAIN);
            let alpha = if desired < self.agc_gain { 0.25 } else { 0.06 };
            self.agc_gain += (desired - self.agc_gain) * alpha;
        }

        let gain = self.agc_gain;
        for s in samples.iter_mut() {
            let boosted = *s * gain;
            *s = if boosted.abs() > 0.85 {
                0.85 * boosted.signum() + 0.14 * ((boosted - 0.85 * boosted.signum()) / 0.15).tanh()
            } else {
                boosted
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_drift_and_asr_hygiene_cover_real_voice_artifacts() {
        let hindi = classify_script("मैं ब्रन्दर");
        assert!(hindi.is_pure_foreign_drift());
        assert_eq!(hindi.unexpected_script, Some("devanagari"));
        assert!(hindi.is_unexpected_script_for_language(None));
        assert!(hindi.is_unexpected_script_for_language(Some("zh-CN")));
        assert!(!hindi.is_unexpected_script_for_language(Some("hi-IN")));

        let russian = classify_script("Открой сцену");
        assert!(russian.is_unexpected_script_for_language(Some("en-US")));
        assert!(!russian.is_unexpected_script_for_language(Some("ru-RU")));

        // Extended CJK/Latin ranges (halfwidth katakana, decomposed Hangul jamo,
        // Vietnamese Latin Extended Additional, fullwidth Latin) are expected scripts.
        let halfwidth_kana = classify_script("\u{FF83}\u{FF7D}\u{FF84}");
        assert!(!halfwidth_kana.is_likely_drift());
        assert_eq!(halfwidth_kana.cjk, 3);

        let hangul_jamo = classify_script("\u{1100}\u{1161}\u{1102}\u{1161}");
        assert!(!hangul_jamo.is_likely_drift());
        assert_eq!(hangul_jamo.cjk, 4);

        let vietnamese = classify_script("Ti\u{1EBF}ng Vi\u{1EC7}t");
        assert!(!vietnamese.is_likely_drift());
        assert_eq!(vietnamese.unexpected, 0);

        let fullwidth = classify_script("\u{FF21}\u{FF22}\u{FF43}");
        assert!(!fullwidth.is_likely_drift());
        assert_eq!(fullwidth.latin, 3);

        let zh_en = classify_script("打开 Blender 搜索 DCC-MCP");
        assert!(!zh_en.is_likely_drift());
        assert_eq!(zh_en.dominant, "mixed");

        assert!(is_breath_filler("嗯。"));
        assert!(is_isolated_fragment("不是"));
        assert!(is_isolated_fragment("gcc"));
        assert!(is_correction_utterance("是DCC-MCP啊"));
        assert!(!is_correction_utterance("gcc"));

        assert_eq!(normalize_asr_transcript("打开bl ender"), "打开Blender");
        assert_eq!(normalize_asr_transcript("搜索ggg mcp"), "搜索DCC-MCP");
        assert_eq!(normalize_asr_transcript("创建10个水小球"), "创建10个小球");
    }

    #[test]
    fn rejection_classifier_effort_selection_and_window_tracker() {
        assert_eq!(
            LiveRejectionKind::from_code("unsupported_effort"),
            LiveRejectionKind::UnsupportedEffort
        );
        assert!(LiveRejectionKind::UnsupportedEffort.retry_without_effort());
        assert!(!LiveRejectionKind::UnsupportedModel.retry_without_effort());

        assert_eq!(
            select_fast_live_effort(&["none", "high", "ultra", "persistent"], Some("ultra")),
            Some("none")
        );
        assert_eq!(
            select_fast_live_effort(&["low", "none"], Some("low")),
            Some("none")
        );
        assert_eq!(
            select_fast_live_effort(&["low", "medium", "high"], Some("medium")),
            Some("low")
        );
        assert_eq!(
            select_fast_live_effort(&["medium", "high"], Some("medium")),
            Some("medium")
        );

        let mut win = SessionWindowTracker::new(10);
        assert!(win.needs_opening());
        assert!(!win.should_rollover());
        for _ in 0..10 {
            win.record_turn();
        }
        assert!(!win.needs_opening());
        assert!(win.should_rollover());
        win.reset();
        assert!(win.needs_opening());
    }

    #[test]
    fn audio_conditioner_gates_hum_and_boosts_quiet_speech() {
        let mut cond = VoiceAudioConditioner::default();
        let mut hum = vec![0.0008_f32; 960];
        cond.condition_frame(&mut hum);
        assert!(hum.iter().all(|&s| s == 0.0));

        let mut quiet = vec![0.01_f32; 960];
        for _ in 0..12 {
            quiet.fill(0.01);
            cond.condition_frame(&mut quiet);
        }
        let rms = (quiet.iter().map(|s| s * s).sum::<f32>() / quiet.len() as f32).sqrt();
        assert!(rms > 0.025, "expected AGC boost > 0.025, got {rms}");
        assert!(quiet.iter().all(|s| s.abs() <= 0.99));
    }

    #[test]
    fn custom_instructions_utf8_truncation_preserves_char_boundaries() {
        assert_eq!(truncate_utf8_bytes("你好世界abc", 6), "你好");
        assert_eq!(truncate_utf8_bytes("你好世界abc", 7), "你好");
        assert_eq!(truncate_utf8_bytes("abc", 32), "abc");
    }
}

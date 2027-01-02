//! Provider-neutral 4-modality prompt/prefix KV-cache and content
//! deduplication primitives for real-time multimodal agents (Text, Image,
//! Audio, Video).
//!
//! Zero external dependencies, `#![forbid(unsafe_code)]`, and completely
//! independent of CueMesh scheduling, execution, or vendor-specific APIs:
//!
//! 1. **Text (`PrefixKvLane` prefix pinning + repeating context block dedup)**:
//!    - Pins immutable instruction prefixes via 64-bit FNV-1a digest so
//!      session prefix bytes never drift mid-epoch (`cache_key` rotates only
//!      on explicit reset, model switch, or system-instruction change).
//!    - Deduplicates unchanged repeating context slots (e.g. UI/DOM/scene trees)
//!      by content digest so consecutive turns never re-send identical blocks.
//! 2. **Image (perceptual hash dedup + keyframe-priority hysteresis compaction)**:
//!    - Skips re-attaching identical unchanged frames while the active prefix
//!      still holds that frame (`image_dedup_hits`).
//!    - Keeps turns `1..=max_active_images` append-only, then batch-prunes
//!      oldest low-novelty images down to `keep_recent_images` while preserving
//!      up to `max_pinned_keyframes` pinned keyframes and 100% of text history.
//! 3. **Audio (`AudioCacheCursor` + raw clip hash dedup)**:
//!    - Tracks `(last_final_elapsed_ms, last_partial_hash, last_melody_rev,
//!      last_raw_audio_hash)` per lane so each turn emits only newly arrived or
//!      changed audio deltas instead of repeating rolling history.
//! 4. **Video / Filmstrip (`ContentLruCache<u64>` tile dedup)**:
//!    - Bounded LRU of uploaded filmstrip tile digests so multi-frame strips
//!      omit tiles already transmitted on the lane (unless freshly pinned).

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static CACHE_KEY_NONCE: AtomicU64 = AtomicU64::new(1);

/// Stable 64-bit FNV-1a digest for fast byte-exact prefix, text, audio, and
/// frame hashing.
#[inline]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Provider-neutral adaptive visual detail tier for per-turn media budgeting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MediaDetail {
    Low,
    #[default]
    Medium,
    High,
}

impl MediaDetail {
    /// Canonical lowercase wire label (`"low"`, `"medium"`, `"high"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Multimodal content class tracked by the 4-modality KV-cache engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ModalityKind {
    Text,
    Image,
    Audio,
    Video,
}

impl ModalityKind {
    /// Canonical lowercase label (`"text"`, `"image"`, `"audio"`, `"video"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }
}

/// Eviction, retention, and LRU sizing configuration for one stateful
/// multimodal prefix KV-cache lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KvLaneConfig {
    /// Maximum live images kept append-only before triggering one batch prune.
    /// Set to `0` for text-only lanes (disables image batch compaction).
    pub max_active_images: usize,
    /// Number of most-recent images retained after batch pruning.
    pub keep_recent_images: usize,
    /// Maximum earlier pinned keyframes preserved across batch prunes.
    pub max_pinned_keyframes: usize,
    /// Maximum text turns kept in the sliding conversation window (`0` = unbounded).
    pub max_text_turns: usize,
    /// Bounded LRU capacity for deduplicating filmstrip/video tile hashes.
    pub video_tile_capacity: usize,
}

impl KvLaneConfig {
    /// Visual desktop/viewport lane preset: append-only up to 18 frames, then
    /// batch-prune down to 6 recent frames plus up to 3 pinned keyframes while
    /// keeping 180 text turns intact.
    pub const VISUAL: Self = Self {
        max_active_images: 18,
        keep_recent_images: 6,
        max_pinned_keyframes: 3,
        max_text_turns: 180,
        video_tile_capacity: 32,
    };

    /// Compact text-only voice/intent router preset.
    pub const ROUTER: Self = Self {
        max_active_images: 0,
        keep_recent_images: 0,
        max_pinned_keyframes: 0,
        max_text_turns: 10,
        video_tile_capacity: 1,
    };
}

impl Default for KvLaneConfig {
    fn default() -> Self {
        Self::VISUAL
    }
}

/// One completed multimodal conversation turn stored in a prefix lane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedTurn {
    pub user_text: String,
    pub user_image_data_url: Option<String>,
    pub image_hash: Option<u64>,
    pub pinned_keyframe: bool,
    pub user_audio_b64: Option<String>,
    pub audio_mime: Option<String>,
    pub audio_hash: Option<u64>,
    pub assistant_text: String,
}

impl CachedTurn {
    /// Construct a text/optional-image turn with an automatic FNV-1a image digest.
    pub fn new(
        user_text: String,
        user_image_data_url: Option<String>,
        assistant_text: String,
    ) -> Self {
        let image_hash = user_image_data_url
            .as_deref()
            .map(|u| fnv1a64(u.as_bytes()));
        Self {
            user_text,
            user_image_data_url,
            image_hash,
            pinned_keyframe: false,
            user_audio_b64: None,
            audio_mime: None,
            audio_hash: None,
            assistant_text,
        }
    }

    /// Construct a full multimodal turn with optional perceptual frame hash,
    /// keyframe pin flag, and `(mime, base64_payload)` audio attachment.
    pub fn with_multimodal(
        user_text: String,
        user_image_data_url: Option<String>,
        frame_luma_hash: Option<u64>,
        pinned_keyframe: bool,
        user_audio: Option<(String, String)>,
        assistant_text: String,
    ) -> Self {
        let image_hash = frame_luma_hash.or_else(|| {
            user_image_data_url
                .as_deref()
                .map(|u| fnv1a64(u.as_bytes()))
        });
        let (user_audio_b64, audio_mime, audio_hash) = match user_audio {
            Some((mime, b64)) => {
                let hash = fnv1a64(b64.as_bytes());
                (Some(b64), Some(mime), Some(hash))
            }
            None => (None, None, None),
        };
        Self {
            user_text,
            user_image_data_url,
            image_hash,
            pinned_keyframe,
            user_audio_b64,
            audio_mime,
            audio_hash,
            assistant_text,
        }
    }

    /// Returns true if this turn currently carries an active payload for `modality`.
    pub fn has_modality(&self, modality: ModalityKind) -> bool {
        match modality {
            ModalityKind::Text => !self.user_text.is_empty() || !self.assistant_text.is_empty(),
            ModalityKind::Image => self.user_image_data_url.is_some(),
            ModalityKind::Audio => self.user_audio_b64.is_some(),
            ModalityKind::Video => self.user_image_data_url.is_some() && self.pinned_keyframe,
        }
    }
}

/// Server-reported prompt token usage for a single turn.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TurnCacheUsage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
}

impl TurnCacheUsage {
    /// Percentage of input tokens served from prompt/prefix cache (`[0.0, 100.0]`).
    pub fn hit_rate_pct(self) -> f64 {
        if self.input_tokens == 0 {
            0.0
        } else {
            (self.cached_tokens.min(self.input_tokens) as f64 * 100.0) / self.input_tokens as f64
        }
    }
}

/// Cumulative 4-modality KV-cache and deduplication telemetry.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KvCacheMetrics {
    pub turns_committed: u64,
    pub prefix_resets: u64,
    pub images_pruned_total: u64,
    pub input_tokens_total: u64,
    pub cached_tokens_total: u64,
    pub text_block_dedup_hits: u64,
    pub image_dedup_hits: u64,
    pub audio_dedup_hits: u64,
    pub video_tile_dedup_hits: u64,
}

impl KvCacheMetrics {
    /// Cumulative prefix-cache hit percentage (`[0.0, 100.0]`).
    pub fn hit_rate_pct(self) -> f64 {
        if self.input_tokens_total == 0 {
            0.0
        } else {
            (self.cached_tokens_total.min(self.input_tokens_total) as f64 * 100.0)
                / self.input_tokens_total as f64
        }
    }

    /// Deduplication hit count for a single modality.
    pub fn dedup_hits(self, modality: ModalityKind) -> u64 {
        match modality {
            ModalityKind::Text => self.text_block_dedup_hits,
            ModalityKind::Image => self.image_dedup_hits,
            ModalityKind::Audio => self.audio_dedup_hits,
            ModalityKind::Video => self.video_tile_dedup_hits,
        }
    }

    /// Sum of deduplication hits across all four modalities.
    pub fn total_dedup_hits(self) -> u64 {
        self.text_block_dedup_hits
            .saturating_add(self.image_dedup_hits)
            .saturating_add(self.audio_dedup_hits)
            .saturating_add(self.video_tile_dedup_hits)
    }

    /// Saturating accumulation of another lane's telemetry into `self`.
    pub fn merge(&mut self, other: Self) {
        self.turns_committed = self.turns_committed.saturating_add(other.turns_committed);
        self.prefix_resets = self.prefix_resets.saturating_add(other.prefix_resets);
        self.images_pruned_total = self
            .images_pruned_total
            .saturating_add(other.images_pruned_total);
        self.input_tokens_total = self
            .input_tokens_total
            .saturating_add(other.input_tokens_total);
        self.cached_tokens_total = self
            .cached_tokens_total
            .saturating_add(other.cached_tokens_total);
        self.text_block_dedup_hits = self
            .text_block_dedup_hits
            .saturating_add(other.text_block_dedup_hits);
        self.image_dedup_hits = self.image_dedup_hits.saturating_add(other.image_dedup_hits);
        self.audio_dedup_hits = self.audio_dedup_hits.saturating_add(other.audio_dedup_hits);
        self.video_tile_dedup_hits = self
            .video_tile_dedup_hits
            .saturating_add(other.video_tile_dedup_hits);
    }
}

/// Per-lane append-only audio cursor preventing redundant re-transmission of
/// already-cached transcript segments, melodies, or raw audio clips.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AudioCacheCursor {
    pub last_final_elapsed_ms: u64,
    pub last_partial_hash: u64,
    pub last_melody_rev: u64,
    pub last_raw_audio_hash: Option<u64>,
}

/// Parameters for preparing a multimodal turn on a [`PrefixKvLane`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MultimodalTurnInput<'a> {
    pub model: &'a str,
    pub next_instructions: Option<&'a str>,
    pub default_instructions: &'a str,
    pub config: KvLaneConfig,
    pub frame_luma_hash: Option<u64>,
    pub force_attach_image: bool,
    pub raw_audio_hash: Option<u64>,
}

impl<'a> MultimodalTurnInput<'a> {
    /// Construct a turn input with no image or audio deduplication hashes.
    pub fn new(model: &'a str, default_instructions: &'a str, config: KvLaneConfig) -> Self {
        Self {
            model,
            next_instructions: None,
            default_instructions,
            config,
            frame_luma_hash: None,
            force_attach_image: false,
            raw_audio_hash: None,
        }
    }
}

/// Immutable snapshot taken before performing network I/O for a turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedKvTurn {
    pub cache_key: String,
    pub instructions: String,
    pub instructions_hash: u64,
    pub history: Vec<CachedTurn>,
    pub turn_index: usize,
    pub images_pruned: usize,
    pub image_dedup_skipped: bool,
    pub audio_dedup_skipped: bool,
}

/// Zero-dependency bounded content-addressable LRU cache keyed by 64-bit digest.
#[derive(Clone, Debug)]
pub struct ContentLruCache<V> {
    capacity: usize,
    entries: HashMap<u64, V>,
    order: VecDeque<u64>,
    hits: u64,
    misses: u64,
}

impl<V: Clone> ContentLruCache<V> {
    /// Create a bounded LRU cache holding at least 1 entry.
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: HashMap::with_capacity(cap),
            order: VecDeque::with_capacity(cap),
            hits: 0,
            misses: 0,
        }
    }

    /// Configured maximum entry count.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Current cached entry count.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when the cache contains no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total cache lookup hits recorded by [`Self::get`].
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Total cache lookup misses recorded by [`Self::get`].
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// Drop all entries without clearing lifetime hit/miss telemetry.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    /// Non-mutating membership check (does not alter recency or hit/miss stats).
    pub fn contains(&self, key: u64) -> bool {
        self.entries.contains_key(&key)
    }

    /// Fetch and promote `key` to most-recently-used, recording a hit or miss.
    pub fn get(&mut self, key: u64) -> Option<V> {
        if let Some(val) = self.entries.get(&key).cloned() {
            self.hits = self.hits.saturating_add(1);
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
            Some(val)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Insert or update `key`, evicting the least-recently-used key when full.
    pub fn insert(&mut self, key: u64, value: V) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.entries.entry(key) {
            entry.insert(value);
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
            return;
        }
        while self.entries.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.entries.insert(key, value);
        self.order.push_back(key);
    }

    /// Lookup hit rate percentage (`[0.0, 100.0]`).
    pub fn hit_rate_pct(&self) -> f64 {
        let total = self.hits.saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            (self.hits as f64 * 100.0) / total as f64
        }
    }
}

/// Stateful per-lane 4-modality prompt/prefix KV-cache coordinator.
#[derive(Clone, Debug)]
pub struct PrefixKvLane {
    lane_tag: String,
    epoch: u64,
    cache_key: String,
    config: KvLaneConfig,
    model: String,
    instructions: String,
    instructions_hash: u64,
    turns: Vec<CachedTurn>,
    dirty: bool,
    metrics: KvCacheMetrics,
    text_block_hashes: HashMap<String, u64>,
    last_frame_luma_hash: Option<u64>,
    audio_cursor: AudioCacheCursor,
    video_tiles: ContentLruCache<u64>,
}

impl PrefixKvLane {
    /// Construct a lane using [`KvLaneConfig::VISUAL`].
    pub fn new(lane_tag: impl Into<String>) -> Self {
        Self::with_config(lane_tag, KvLaneConfig::VISUAL)
    }

    /// Construct a lane with an explicit [`KvLaneConfig`].
    pub fn with_config(lane_tag: impl Into<String>, config: KvLaneConfig) -> Self {
        let tag = lane_tag.into();
        let cache_key = make_cache_key(&tag, 0);
        Self {
            lane_tag: tag,
            epoch: 0,
            cache_key,
            config,
            model: String::new(),
            instructions: String::new(),
            instructions_hash: 0,
            turns: Vec::new(),
            dirty: false,
            metrics: KvCacheMetrics::default(),
            text_block_hashes: HashMap::new(),
            last_frame_luma_hash: None,
            audio_cursor: AudioCacheCursor::default(),
            video_tiles: ContentLruCache::with_capacity(config.video_tile_capacity),
        }
    }

    /// Caller-assigned lane identifier.
    pub fn lane_tag(&self) -> &str {
        &self.lane_tag
    }

    /// Monotonic reset epoch counter for this lane.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Default retention/eviction configuration associated with this lane.
    pub fn config(&self) -> KvLaneConfig {
        self.config
    }

    /// Update the lane's default retention/eviction configuration.
    pub fn set_config(&mut self, config: KvLaneConfig) {
        self.config = config;
        if self.video_tiles.capacity() != config.video_tile_capacity.max(1) {
            self.video_tiles = ContentLruCache::with_capacity(config.video_tile_capacity);
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    pub fn len(&self) -> usize {
        self.turns.len()
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Opaque cache affinity key rotated only on prefix/model/lane reset.
    pub fn cache_key(&self) -> &str {
        &self.cache_key
    }

    /// Currently pinned model identifier (empty before the first prepared turn).
    pub fn model(&self) -> &str {
        &self.model
    }

    /// 64-bit FNV-1a digest of the currently pinned system instructions.
    pub fn instructions_hash(&self) -> u64 {
        self.instructions_hash
    }

    /// Snapshot of cumulative 4-modality telemetry for this lane.
    pub fn metrics(&self) -> KvCacheMetrics {
        self.metrics
    }

    /// Snapshot of the lane's append-only audio cursor.
    pub fn audio_cursor(&self) -> AudioCacheCursor {
        self.audio_cursor
    }

    /// Clear conversation history and all 4-modality cursors, rotating `cache_key`.
    pub fn reset(&mut self) {
        if !self.turns.is_empty() || !self.instructions.is_empty() {
            self.metrics.prefix_resets = self.metrics.prefix_resets.saturating_add(1);
        }
        self.epoch = self.epoch.saturating_add(1);
        self.cache_key = make_cache_key(&self.lane_tag, self.epoch);
        self.model.clear();
        self.instructions.clear();
        self.instructions_hash = 0;
        self.turns.clear();
        self.dirty = false;
        self.text_block_hashes.clear();
        self.last_frame_luma_hash = None;
        self.audio_cursor = AudioCacheCursor::default();
        self.video_tiles.clear();
    }

    /// Text modality delta filter: returns `true` when `content` differs from
    /// the last block sent on `slot` (e.g. `"ui"`, `"dom"`, `"scene"`), updating
    /// the slot digest; returns `false` and records a dedup hit when unchanged.
    pub fn should_emit_text_block(&mut self, slot: &str, content: &str) -> bool {
        let hash = fnv1a64(content.as_bytes());
        if self.text_block_hashes.get(slot) == Some(&hash) {
            self.metrics.text_block_dedup_hits =
                self.metrics.text_block_dedup_hits.saturating_add(1);
            false
        } else {
            self.text_block_hashes.insert(slot.to_owned(), hash);
            true
        }
    }

    /// Audio modality delta tracker: advances the monotonic audio cursor when
    /// new audio metadata was emitted, or records an `audio_dedup_hits` event
    /// when an unchanged transcript/melody was skipped.
    pub fn record_audio_delta(
        &mut self,
        new_final_elapsed_ms: u64,
        partial_hash: u64,
        melody_rev: Option<u64>,
        emitted_any: bool,
    ) {
        if !emitted_any {
            self.metrics.audio_dedup_hits = self.metrics.audio_dedup_hits.saturating_add(1);
            return;
        }
        self.audio_cursor.last_final_elapsed_ms = self
            .audio_cursor
            .last_final_elapsed_ms
            .max(new_final_elapsed_ms);
        self.audio_cursor.last_partial_hash = partial_hash;
        if let Some(rev) = melody_rev {
            self.audio_cursor.last_melody_rev = self.audio_cursor.last_melody_rev.max(rev);
        }
    }

    /// Video/filmstrip modality delta filter: given `(tile_hash, session_ms, pinned)`
    /// candidates for a temporal filmstrip, returns a boolean mask keeping ONLY
    /// tiles not yet transmitted on this lane (plus freshly pinned tiles),
    /// recording each skipped tile in `video_tile_dedup_hits`.
    pub fn filter_video_tiles(&mut self, tiles: &[(u64, u64, bool)]) -> Vec<bool> {
        let mut keep = Vec::with_capacity(tiles.len());
        for &(tile_hash, session_ms, pinned) in tiles {
            if !pinned && self.video_tiles.get(tile_hash).is_some() {
                self.metrics.video_tile_dedup_hits =
                    self.metrics.video_tile_dedup_hits.saturating_add(1);
                keep.push(false);
            } else {
                self.video_tiles.insert(tile_hash, session_ms);
                keep.push(true);
            }
        }
        keep
    }

    /// Prepare a snapshot for a text-only or default turn while enforcing
    /// immutable prefix identity and keyframe-aware hysteresis compaction.
    pub fn prepare_turn(
        &mut self,
        model: &str,
        next_instructions: Option<&str>,
        default_instructions: &str,
        config: KvLaneConfig,
    ) -> PreparedKvTurn {
        self.prepare_multimodal_turn(&MultimodalTurnInput {
            model,
            next_instructions,
            default_instructions,
            config,
            frame_luma_hash: None,
            force_attach_image: false,
            raw_audio_hash: None,
        })
    }

    /// Prepare a snapshot for a multimodal turn, enforcing immutable prefix
    /// identity, frame and audio clip deduplication, and keyframe-priority
    /// hysteresis batch compaction.
    pub fn prepare_multimodal_turn(&mut self, input: &MultimodalTurnInput<'_>) -> PreparedKvTurn {
        if !self.model.is_empty() && self.model != input.model {
            self.reset();
        }
        if self.model.is_empty() {
            self.model = input.model.to_owned();
        }
        if let Some(sys) = input.next_instructions {
            let sys_hash = fnv1a64(sys.as_bytes());
            if self.instructions.is_empty() || self.instructions_hash != sys_hash {
                if !self.turns.is_empty() {
                    self.metrics.prefix_resets = self.metrics.prefix_resets.saturating_add(1);
                    self.epoch = self.epoch.saturating_add(1);
                    self.cache_key = make_cache_key(&self.lane_tag, self.epoch);
                    self.turns.clear();
                    self.text_block_hashes.clear();
                    self.last_frame_luma_hash = None;
                    self.audio_cursor = AudioCacheCursor::default();
                    self.video_tiles.clear();
                }
                self.instructions = sys.to_owned();
                self.instructions_hash = sys_hash;
            }
        } else if self.instructions.is_empty() {
            self.instructions = input.default_instructions.to_owned();
            self.instructions_hash = fnv1a64(self.instructions.as_bytes());
        }

        let images_pruned = self.compact_if_needed(input.config);
        let image_still_live =
            input.frame_luma_hash.is_some()
                && self.turns.iter().rev().any(|t| {
                    t.image_hash == input.frame_luma_hash && t.user_image_data_url.is_some()
                });
        let image_dedup_skipped = !input.force_attach_image
            && !self.turns.is_empty()
            && input.frame_luma_hash.is_some()
            && input.frame_luma_hash == self.last_frame_luma_hash
            && image_still_live;
        if image_dedup_skipped {
            self.metrics.image_dedup_hits = self.metrics.image_dedup_hits.saturating_add(1);
        }

        let audio_dedup_skipped = input.raw_audio_hash.is_some()
            && input.raw_audio_hash == self.audio_cursor.last_raw_audio_hash;
        if audio_dedup_skipped {
            self.metrics.audio_dedup_hits = self.metrics.audio_dedup_hits.saturating_add(1);
        }

        PreparedKvTurn {
            cache_key: self.cache_key.clone(),
            instructions: self.instructions.clone(),
            instructions_hash: self.instructions_hash,
            history: self.turns.clone(),
            turn_index: self.turns.len() + 1,
            images_pruned,
            image_dedup_skipped,
            audio_dedup_skipped,
        }
    }

    /// Keyframe-aware hysteresis batch compaction:
    /// - Strictly append-only while active images `<= config.max_active_images`.
    /// - When exceeded, retains the `config.keep_recent_images` newest images
    ///   plus up to `config.max_pinned_keyframes` older pinned keyframes, and
    ///   strips raw image payloads from all other older turns in a single batch
    ///   while keeping 100% of text and audio metadata intact.
    pub fn compact_if_needed(&mut self, config: KvLaneConfig) -> usize {
        if config.max_text_turns > 0 && self.turns.len() > config.max_text_turns {
            let excess = self.turns.len() - config.max_text_turns;
            self.turns.drain(..excess);
        }
        if config.max_active_images == 0 {
            return 0;
        }
        let img_indices: Vec<usize> = self
            .turns
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| t.user_image_data_url.is_some().then_some(idx))
            .collect();
        if img_indices.len() <= config.max_active_images {
            return 0;
        }
        let keep_recent = config.keep_recent_images.min(config.max_active_images);
        let recent_start = img_indices.len().saturating_sub(keep_recent);
        let older_candidates = &img_indices[..recent_start];
        let mut pinned_keep: Vec<usize> = older_candidates
            .iter()
            .copied()
            .filter(|&idx| self.turns[idx].pinned_keyframe)
            .collect();
        if pinned_keep.len() > config.max_pinned_keyframes {
            let drop_n = pinned_keep.len() - config.max_pinned_keyframes;
            pinned_keep.drain(..drop_n);
        }
        let mut pruned = 0usize;
        for &idx in older_candidates {
            if pinned_keep.contains(&idx) {
                continue;
            }
            self.turns[idx].user_image_data_url = None;
            pruned += 1;
        }
        self.metrics.images_pruned_total = self
            .metrics
            .images_pruned_total
            .saturating_add(pruned as u64);
        pruned
    }

    /// Commit a completed turn append-only if the lane still belongs to the same
    /// `(model, instructions_hash)` epoch, updating dedup cursors and cache
    /// usage telemetry. Returns `true` when committed, `false` if discarded due
    /// to an intervening reset or epoch change.
    pub fn commit_turn(
        &mut self,
        model: &str,
        instructions_hash: u64,
        turn: CachedTurn,
        usage: Option<TurnCacheUsage>,
    ) -> bool {
        if self.model != model || self.instructions_hash != instructions_hash {
            return false;
        }
        if turn.user_image_data_url.is_some()
            && let Some(hash) = turn.image_hash
        {
            self.last_frame_luma_hash = Some(hash);
        }
        if let Some(audio_hash) = turn.audio_hash {
            self.audio_cursor.last_raw_audio_hash = Some(audio_hash);
        }
        self.dirty = true;
        self.turns.push(turn);
        self.metrics.turns_committed = self.metrics.turns_committed.saturating_add(1);
        if let Some(u) = usage {
            self.metrics.input_tokens_total = self
                .metrics
                .input_tokens_total
                .saturating_add(u.input_tokens);
            self.metrics.cached_tokens_total = self
                .metrics
                .cached_tokens_total
                .saturating_add(u.cached_tokens);
        }
        true
    }
}

/// Multi-lane 4-modality KV-cache coordinator managing named [`PrefixKvLane`]
/// instances with aggregated telemetry and dirty-lane recycling.
#[derive(Clone, Debug)]
pub struct KvCacheEngine {
    default_config: KvLaneConfig,
    lanes: BTreeMap<String, PrefixKvLane>,
}

impl KvCacheEngine {
    /// Create an empty multi-lane engine using [`KvLaneConfig::VISUAL`] as the
    /// default for lazily created lanes.
    pub fn new() -> Self {
        Self::with_default_config(KvLaneConfig::VISUAL)
    }

    /// Create an empty multi-lane engine with an explicit default [`KvLaneConfig`].
    pub fn with_default_config(default_config: KvLaneConfig) -> Self {
        Self {
            default_config,
            lanes: BTreeMap::new(),
        }
    }

    /// Register (or replace) a named lane with an explicit [`KvLaneConfig`].
    pub fn register_lane(
        &mut self,
        lane_tag: impl Into<String>,
        config: KvLaneConfig,
    ) -> &mut PrefixKvLane {
        let tag = lane_tag.into();
        self.lanes
            .insert(tag.clone(), PrefixKvLane::with_config(tag.clone(), config));
        self.lanes
            .get_mut(&tag)
            .expect("inserted lane must be present")
    }

    /// Borrow an existing lane by name.
    pub fn lane(&self, lane_tag: &str) -> Option<&PrefixKvLane> {
        self.lanes.get(lane_tag)
    }

    /// Mutably borrow an existing lane by name.
    pub fn lane_mut(&mut self, lane_tag: &str) -> Option<&mut PrefixKvLane> {
        self.lanes.get_mut(lane_tag)
    }

    /// Borrow an existing lane or lazily create one with the engine's default config.
    pub fn lane_or_create(&mut self, lane_tag: &str) -> &mut PrefixKvLane {
        let default_config = self.default_config;
        self.lanes
            .entry(lane_tag.to_owned())
            .or_insert_with(|| PrefixKvLane::with_config(lane_tag, default_config))
    }

    /// Remove and return a lane by name.
    pub fn remove_lane(&mut self, lane_tag: &str) -> Option<PrefixKvLane> {
        self.lanes.remove(lane_tag)
    }

    /// Sorted names of all registered lanes.
    pub fn lane_names(&self) -> Vec<&str> {
        self.lanes.keys().map(String::as_str).collect()
    }

    /// Number of registered lanes.
    pub fn len(&self) -> usize {
        self.lanes.len()
    }

    /// Returns true when no lanes are registered.
    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    /// Reset one lane by name; returns `true` if the lane existed.
    pub fn reset_lane(&mut self, lane_tag: &str) -> bool {
        if let Some(lane) = self.lanes.get_mut(lane_tag) {
            lane.reset();
            true
        } else {
            false
        }
    }

    /// Reset every lane currently marked dirty, returning the count recycled.
    pub fn recycle_dirty_lanes(&mut self) -> usize {
        let mut recycled = 0usize;
        for lane in self.lanes.values_mut() {
            if lane.is_dirty() {
                lane.reset();
                recycled += 1;
            }
        }
        recycled
    }

    /// Reset all registered lanes.
    pub fn reset_all(&mut self) {
        for lane in self.lanes.values_mut() {
            lane.reset();
        }
    }

    /// Aggregate 4-modality telemetry across every registered lane.
    pub fn aggregate_metrics(&self) -> KvCacheMetrics {
        let mut total = KvCacheMetrics::default();
        for lane in self.lanes.values() {
            total.merge(lane.metrics());
        }
        total
    }
}

impl Default for KvCacheEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn make_cache_key(tag: &str, epoch: u64) -> String {
    let seq = CACHE_KEY_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let entropy = {
        let state = RandomState::new();
        let mut hasher = state.build_hasher();
        hasher.write_u64(seq);
        hasher.write_u64(epoch);
        hasher.write_u64(nanos);
        hasher.write(tag.as_bytes());
        hasher.finish()
    };
    let mut seed = [0u8; 24];
    seed[..8].copy_from_slice(&entropy.to_le_bytes());
    seed[8..16].copy_from_slice(&seq.to_le_bytes());
    seed[16..24].copy_from_slice(&epoch.to_le_bytes());
    let salt = fnv1a64(&seed);
    let safe_tag: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let safe_tag = if safe_tag.is_empty() {
        "lane"
    } else {
        safe_tag.as_str()
    };
    format!("pa-kv-{safe_tag}-e{epoch}-{salt:012x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_is_deterministic_and_distinct() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"prefix-v1"), fnv1a64(b"prefix-v1"));
        assert_ne!(fnv1a64(b"prefix-v1"), fnv1a64(b"prefix-v2"));
    }

    #[test]
    fn media_detail_and_modality_kind_labels_are_provider_neutral() {
        assert_eq!(MediaDetail::default(), MediaDetail::Medium);
        assert_eq!(MediaDetail::Low.as_str(), "low");
        assert_eq!(MediaDetail::Medium.as_str(), "medium");
        assert_eq!(MediaDetail::High.as_str(), "high");

        assert_eq!(ModalityKind::Text.as_str(), "text");
        assert_eq!(ModalityKind::Image.as_str(), "image");
        assert_eq!(ModalityKind::Audio.as_str(), "audio");
        assert_eq!(ModalityKind::Video.as_str(), "video");
    }

    #[test]
    fn text_prefix_pinning_and_context_block_dedup() {
        let mut lane = PrefixKvLane::new("text-lane");
        let cfg = KvLaneConfig::VISUAL;

        // First prepare pins the prefix and model.
        let p1 = lane.prepare_turn("model-alpha", Some("IMMUTABLE_SYS_A"), "DEF", cfg);
        assert_eq!(p1.turn_index, 1);
        assert_eq!(p1.instructions, "IMMUTABLE_SYS_A");
        assert_eq!(p1.instructions_hash, fnv1a64(b"IMMUTABLE_SYS_A"));
        assert!(lane.commit_turn(
            "model-alpha",
            p1.instructions_hash,
            CachedTurn::new("u1".into(), None, "a1".into()),
            Some(TurnCacheUsage {
                input_tokens: 1000,
                cached_tokens: 0,
            }),
        ));

        // Context block dedup across independent slots.
        assert!(lane.should_emit_text_block("ui", "TREE: button#1 Start"));
        assert!(!lane.should_emit_text_block("ui", "TREE: button#1 Start"));
        assert!(lane.should_emit_text_block("dom", "TREE: button#1 Start"));
        assert!(lane.should_emit_text_block("ui", "TREE: button#1 Next"));
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Text), 1);

        // Identical instructions preserve cache key and history.
        let p2 = lane.prepare_turn("model-alpha", Some("IMMUTABLE_SYS_A"), "DEF", cfg);
        assert_eq!(p2.cache_key, p1.cache_key);
        assert_eq!(p2.history.len(), 1);
        assert_eq!(lane.metrics().prefix_resets, 0);

        // Changing instructions rotates cache_key, clears history and text block digests.
        let p3 = lane.prepare_turn("model-alpha", Some("IMMUTABLE_SYS_B"), "DEF", cfg);
        assert_ne!(p3.cache_key, p2.cache_key);
        assert!(p3.history.is_empty());
        assert_eq!(lane.metrics().prefix_resets, 1);
        assert!(lane.should_emit_text_block("ui", "TREE: button#1 Next"));

        // Stale epoch commit is safely rejected.
        assert!(!lane.commit_turn(
            "model-alpha",
            p1.instructions_hash,
            CachedTurn::new("stale".into(), None, "ignored".into()),
            None,
        ));
        assert!(lane.is_empty());

        // Switching models also rotates the lane epoch and cache key.
        assert!(lane.commit_turn(
            "model-alpha",
            p3.instructions_hash,
            CachedTurn::new("u3".into(), None, "a3".into()),
            None,
        ));
        let p4 = lane.prepare_turn("model-beta", None, "DEF", cfg);
        assert_ne!(p4.cache_key, p3.cache_key);
        assert_eq!(p4.instructions, "DEF");
        assert!(p4.history.is_empty());
        assert_eq!(lane.metrics().prefix_resets, 2);
    }

    #[test]
    fn image_perceptual_dedup_and_keyframe_priority_hysteresis_compaction() {
        let mut lane = PrefixKvLane::new("visual-0");
        let cfg = KvLaneConfig::VISUAL;
        let initial_key = lane.cache_key().to_owned();

        // Append-only turns up to max_active_images incur zero pruning.
        for t in 1..=cfg.max_active_images {
            let prep = lane.prepare_turn("model-vision", Some("SYS_VISUAL"), "DEF", cfg);
            assert_eq!(prep.images_pruned, 0);
            assert_eq!(prep.cache_key, initial_key);
            // Pin turns 2, 3, 4, 5 (4 pinned frames, exceeding max_pinned_keyframes = 3).
            let pinned = (2..=5).contains(&t);
            assert!(lane.commit_turn(
                "model-vision",
                prep.instructions_hash,
                CachedTurn::with_multimodal(
                    format!("Turn {t}: prompt #{t}"),
                    Some(format!("data:image/jpeg;base64,IMG{t}")),
                    Some(t as u64 * 997),
                    pinned,
                    None,
                    format!("action step {t}"),
                ),
                Some(TurnCacheUsage {
                    input_tokens: 1000,
                    cached_tokens: if t == 1 { 0 } else { 880 },
                }),
            ));
        }

        // Identical frame hash on next turn is dedup-skipped without force flag.
        let last_hash = cfg.max_active_images as u64 * 997;
        let dedup_prep = lane.prepare_multimodal_turn(&MultimodalTurnInput {
            model: "model-vision",
            next_instructions: None,
            default_instructions: "DEF",
            config: cfg,
            frame_luma_hash: Some(last_hash),
            force_attach_image: false,
            raw_audio_hash: None,
        });
        assert!(dedup_prep.image_dedup_skipped);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Image), 1);

        // force_attach_image overrides image dedup.
        let forced_prep = lane.prepare_multimodal_turn(&MultimodalTurnInput {
            model: "model-vision",
            next_instructions: None,
            default_instructions: "DEF",
            config: cfg,
            frame_luma_hash: Some(last_hash),
            force_attach_image: true,
            raw_audio_hash: None,
        });
        assert!(!forced_prep.image_dedup_skipped);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Image), 1);

        // Overflow turn triggers one batch prune preserving keep_recent_images (6)
        // plus newest max_pinned_keyframes (3: turns 3, 4, 5) = 9 images.
        assert!(lane.commit_turn(
            "model-vision",
            fnv1a64(b"SYS_VISUAL"),
            CachedTurn::with_multimodal(
                "Turn overflow".into(),
                Some("data:image/jpeg;base64,IMG_OVERFLOW".into()),
                Some(99_999),
                false,
                None,
                "action overflow".into(),
            ),
            None,
        ));
        let compacted = lane.prepare_turn("model-vision", None, "DEF", cfg);
        let expected_kept = cfg.keep_recent_images + cfg.max_pinned_keyframes;
        assert_eq!(
            compacted.images_pruned,
            (cfg.max_active_images + 1) - expected_kept
        );
        assert_eq!(compacted.history.len(), cfg.max_active_images + 1);
        // Turn 1 (unpinned) and Turn 2 (oldest excess pinned) were pruned while keeping text.
        assert!(compacted.history[0].user_image_data_url.is_none());
        assert_eq!(compacted.history[0].user_text, "Turn 1: prompt #1");
        assert!(compacted.history[1].user_image_data_url.is_none());
        // Most recent 3 pinned keyframes (turns 3, 4, 5 -> indices 2, 3, 4) survived.
        assert!(compacted.history[2].user_image_data_url.is_some());
        assert!(compacted.history[3].user_image_data_url.is_some());
        assert!(compacted.history[4].user_image_data_url.is_some());
        // Latest frame survived.
        assert!(
            compacted
                .history
                .last()
                .expect("non-empty")
                .user_image_data_url
                .is_some()
        );
        assert!(lane.metrics().hit_rate_pct() > 80.0);

        // Next turn stays append-only with 0 pruned.
        let steady = lane.prepare_turn("model-vision", None, "DEF", cfg);
        assert_eq!(steady.images_pruned, 0);
    }

    #[test]
    fn audio_delta_cursor_and_raw_clip_dedup() {
        let mut lane = PrefixKvLane::new("audio-lane");
        let cfg = KvLaneConfig::VISUAL;

        // Monotonic audio delta cursor progression and no-delta dedup counting.
        lane.record_audio_delta(1_500, fnv1a64(b"partial-1"), Some(2), true);
        assert_eq!(lane.audio_cursor().last_final_elapsed_ms, 1_500);
        assert_eq!(lane.audio_cursor().last_partial_hash, fnv1a64(b"partial-1"));
        assert_eq!(lane.audio_cursor().last_melody_rev, 2);
        assert_eq!(lane.metrics().audio_dedup_hits, 0);

        // Non-emitted delta increments audio dedup hits without regressing cursor.
        lane.record_audio_delta(500, 0, Some(1), false);
        assert_eq!(lane.audio_cursor().last_final_elapsed_ms, 1_500);
        assert_eq!(lane.audio_cursor().last_melody_rev, 2);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Audio), 1);

        // Raw audio clip deduplication across consecutive turns.
        let audio_payload = "RAW_PCM_BASE64_CLIP_A";
        let audio_hash = fnv1a64(audio_payload.as_bytes());
        let p1 = lane.prepare_multimodal_turn(&MultimodalTurnInput {
            model: "model-audio",
            next_instructions: Some("SYS_AUDIO"),
            default_instructions: "DEF",
            config: cfg,
            frame_luma_hash: None,
            force_attach_image: false,
            raw_audio_hash: Some(audio_hash),
        });
        assert!(!p1.audio_dedup_skipped);
        let turn = CachedTurn::with_multimodal(
            "listen".into(),
            None,
            None,
            false,
            Some(("audio/wav".into(), audio_payload.into())),
            "ack".into(),
        );
        assert!(turn.has_modality(ModalityKind::Audio));
        assert!(lane.commit_turn("model-audio", p1.instructions_hash, turn, None));

        let p2 = lane.prepare_multimodal_turn(&MultimodalTurnInput {
            model: "model-audio",
            next_instructions: None,
            default_instructions: "DEF",
            config: cfg,
            frame_luma_hash: None,
            force_attach_image: false,
            raw_audio_hash: Some(audio_hash),
        });
        assert!(p2.audio_dedup_skipped);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Audio), 2);
    }

    #[test]
    fn video_filmstrip_tile_lru_dedup_and_pinned_override() {
        let cfg = KvLaneConfig {
            video_tile_capacity: 2,
            ..KvLaneConfig::VISUAL
        };
        let mut lane = PrefixKvLane::with_config("video-lane", cfg);

        let mask1 = lane.filter_video_tiles(&[(101, 1000, false), (202, 2000, false)]);
        assert_eq!(mask1, vec![true, true]);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Video), 0);

        // Tile 101 is deduped, tile 202 is pinned so it is kept, tile 303 evicts LRU tile.
        let mask2 =
            lane.filter_video_tiles(&[(101, 1000, false), (202, 2000, true), (303, 3000, false)]);
        assert_eq!(mask2, vec![false, true, true]);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Video), 1);

        // Capacity is 2 (holds 202 and 303), so 101 was evicted and is emitted again.
        let mask3 = lane.filter_video_tiles(&[(101, 4000, false), (303, 4500, false)]);
        assert_eq!(mask3, vec![true, false]);
        assert_eq!(lane.metrics().dedup_hits(ModalityKind::Video), 2);
    }

    #[test]
    fn hit_rate_accounting_and_content_lru_cache_eviction() {
        let cases = [(0u64, 0u64, 0.0f64), (1000, 800, 80.0), (1000, 1200, 100.0)];
        for (input_tokens, cached_tokens, expected) in cases {
            let usage = TurnCacheUsage {
                input_tokens,
                cached_tokens,
            };
            assert!((usage.hit_rate_pct() - expected).abs() < 1e-6);
        }

        let mut cache = ContentLruCache::with_capacity(2);
        assert!(cache.is_empty());
        assert_eq!(cache.capacity(), 2);
        let k1 = fnv1a64(b"frame-1");
        let k2 = fnv1a64(b"frame-2");
        let k3 = fnv1a64(b"frame-3");
        cache.insert(k1, "A");
        cache.insert(k2, "B");
        assert!(cache.contains(k1));
        assert_eq!(cache.get(k1), Some("A"));
        cache.insert(k3, "C");
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(k2), None);
        assert_eq!(cache.get(k1), Some("A"));
        assert_eq!(cache.get(k3), Some("C"));
        assert_eq!(cache.hits(), 3);
        assert_eq!(cache.misses(), 1);
        assert!((cache.hit_rate_pct() - 75.0).abs() < 1e-6);
    }

    #[test]
    fn engine_coordinates_multiple_lanes_recycling_and_aggregate_metrics() {
        let mut engine = KvCacheEngine::new();
        assert!(engine.is_empty());

        engine.register_lane("visual-0", KvLaneConfig::VISUAL);
        engine.register_lane("router", KvLaneConfig::ROUTER);
        assert_eq!(engine.lane_names(), vec!["router", "visual-0"]);

        {
            let visual = engine.lane_mut("visual-0").expect("visual lane");
            let p = visual.prepare_turn("model-v", Some("SYS_V"), "DEF", KvLaneConfig::VISUAL);
            assert!(visual.commit_turn(
                "model-v",
                p.instructions_hash,
                CachedTurn::new("u".into(), None, "a".into()),
                Some(TurnCacheUsage {
                    input_tokens: 1000,
                    cached_tokens: 900,
                }),
            ));
            assert!(visual.should_emit_text_block("ui", "same"));
            assert!(!visual.should_emit_text_block("ui", "same"));
        }

        {
            let router = engine.lane_or_create("router");
            let p = router.prepare_turn("model-r", Some("SYS_R"), "DEF", KvLaneConfig::ROUTER);
            assert!(router.commit_turn(
                "model-r",
                p.instructions_hash,
                CachedTurn::new("hi".into(), None, "ok".into()),
                Some(TurnCacheUsage {
                    input_tokens: 500,
                    cached_tokens: 300,
                }),
            ));
        }

        let agg = engine.aggregate_metrics();
        assert_eq!(agg.turns_committed, 2);
        assert_eq!(agg.input_tokens_total, 1500);
        assert_eq!(agg.cached_tokens_total, 1200);
        assert!((agg.hit_rate_pct() - 80.0).abs() < 1e-6);
        assert_eq!(agg.total_dedup_hits(), 1);

        // Lazy lane created clean is not recycled when dirty lanes recycle.
        let _clean = engine.lane_or_create("visual-1");
        assert_eq!(engine.len(), 3);
        assert_eq!(engine.recycle_dirty_lanes(), 2);
        assert!(engine.lane("visual-0").expect("v0").is_empty());
        assert!(engine.lane("router").expect("r").is_empty());
        assert_eq!(engine.lane("visual-1").expect("v1").epoch(), 0);
        assert!(engine.reset_lane("visual-1"));
        assert!(!engine.reset_lane("missing"));
        assert!(engine.remove_lane("visual-1").is_some());
    }
}

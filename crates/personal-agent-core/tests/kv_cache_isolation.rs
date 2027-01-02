//! Feature-isolation test ensuring `kv-cache` operates completely standalone
//! (`--no-default-features --features kv-cache`) with zero external
//! dependencies and no coupling to `readiness`, `service`, or `http-adapter`.
#![cfg(feature = "kv-cache")]

use personal_agent_core::kv_cache::{
    CachedTurn, ContentLruCache, KvCacheEngine, KvLaneConfig, MediaDetail, ModalityKind,
    MultimodalTurnInput, TurnCacheUsage, fnv1a64,
};

#[test]
fn kv_cache_feature_works_standalone_across_all_four_modalities() {
    let mut engine = KvCacheEngine::with_default_config(KvLaneConfig::VISUAL);
    engine.register_lane("viewport-0", KvLaneConfig::VISUAL);
    engine.register_lane("router", KvLaneConfig::ROUTER);

    assert_eq!(MediaDetail::default(), MediaDetail::Medium);
    assert_eq!(MediaDetail::Low.as_str(), "low");

    let frame_hash = fnv1a64(b"synthetic-luma-frame-01");
    let audio_payload = "U05ZVEhFVElDX0FVRElP";
    let audio_hash = fnv1a64(audio_payload.as_bytes());

    let lane = engine.lane_mut("viewport-0").expect("viewport-0");
    assert!(lane.should_emit_text_block("ui", "panel: idle"));
    assert!(!lane.should_emit_text_block("ui", "panel: idle"));

    let p1 = lane.prepare_multimodal_turn(&MultimodalTurnInput {
        model: "model-alpha",
        next_instructions: Some("SYSTEM_PREFIX"),
        default_instructions: "DEFAULT_PREFIX",
        config: KvLaneConfig::VISUAL,
        frame_luma_hash: Some(frame_hash),
        force_attach_image: false,
        raw_audio_hash: Some(audio_hash),
    });
    assert!(!p1.image_dedup_skipped);
    assert!(!p1.audio_dedup_skipped);
    assert!(lane.commit_turn(
        "model-alpha",
        p1.instructions_hash,
        CachedTurn::with_multimodal(
            "inspect viewport".into(),
            Some("data:image/jpeg;base64,FRAME1".into()),
            Some(frame_hash),
            true,
            Some(("audio/wav".into(), audio_payload.into())),
            "done".into(),
        ),
        Some(TurnCacheUsage {
            input_tokens: 2000,
            cached_tokens: 1600,
        }),
    ));

    let p2 = lane.prepare_multimodal_turn(&MultimodalTurnInput {
        model: "model-alpha",
        next_instructions: None,
        default_instructions: "DEFAULT_PREFIX",
        config: KvLaneConfig::VISUAL,
        frame_luma_hash: Some(frame_hash),
        force_attach_image: false,
        raw_audio_hash: Some(audio_hash),
    });
    assert!(p2.image_dedup_skipped);
    assert!(p2.audio_dedup_skipped);

    let tiles_first = lane.filter_video_tiles(&[(11, 100, false), (22, 200, false)]);
    let tiles_second = lane.filter_video_tiles(&[(11, 100, false), (22, 200, true)]);
    assert_eq!(tiles_first, vec![true, true]);
    assert_eq!(tiles_second, vec![false, true]);

    let metrics = engine.aggregate_metrics();
    assert_eq!(metrics.dedup_hits(ModalityKind::Text), 1);
    assert_eq!(metrics.dedup_hits(ModalityKind::Image), 1);
    assert_eq!(metrics.dedup_hits(ModalityKind::Audio), 1);
    assert_eq!(metrics.dedup_hits(ModalityKind::Video), 1);
    assert_eq!(metrics.total_dedup_hits(), 4);
    assert!((metrics.hit_rate_pct() - 80.0).abs() < 1e-6);

    let mut lru = ContentLruCache::with_capacity(2);
    lru.insert(1, "tile-a");
    lru.insert(2, "tile-b");
    assert_eq!(lru.get(1), Some("tile-a"));
    lru.insert(3, "tile-c");
    assert_eq!(lru.get(2), None);
}

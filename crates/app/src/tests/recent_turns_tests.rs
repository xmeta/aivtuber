//! App-level tests of the performer's recent turns (#80 S1): off by default and
//! byte-identical, an empty ring still asks for an honest answer, and no
//! viewer text ever enters the ring.

use super::*;
use aivtuber_domain::{ThinkingContextSource, ThinkingRequest};

fn app_with(thinking: &CapturingThinking) -> ProductionApp<FixedGenerateRoute> {
    generation_app(
        FixedGenerateRoute {
            reply_context: ReflexContext::default(),
            fallback_variant_group: None,
        },
        thinking.clone(),
        MockTts::default(),
        SecretRedactor::default(),
        None,
        RecordingAudio::default(),
        RecordingAvatar::default(),
    )
}

fn chat_turn<R: RoutePlanner>(app: &mut ProductionApp<R>, sequence: u64, text: &str, now_ms: u64) {
    let mut event = chat_event(sequence);
    event.payload.insert("text".to_owned(), json!(text));
    let raw = serde_json::to_vec(&event).expect("event json");
    app.process_content_bytes(&raw, now_ms, sequence)
        .expect("generation submission");
    wait_for_generation_completion(app, now_ms);
}

fn last_request(thinking: &CapturingThinking) -> ThinkingRequest {
    thinking
        .requests
        .lock()
        .expect("requests")
        .last()
        .expect("a thinking request")
        .clone()
}

fn recent_item(request: &ThinkingRequest) -> Option<String> {
    request
        .curated_context
        .iter()
        .find(|item| item.text.starts_with("recent_turns:"))
        .map(|item| item.text.clone())
}

#[test]
fn with_the_flag_off_the_request_has_no_recent_turns() {
    let thinking = CapturingThinking::default();
    let mut app = app_with(&thinking);
    app.startup().expect("startup");
    chat_turn(&mut app, 60, "hello there", 1_000);
    let request = last_request(&thinking);
    assert!(request.curated_context.is_empty());
    assert!(
        !serde_json::to_string(&request)
            .unwrap()
            .contains("recent_turns")
    );
    assert!(app.recent_turns().is_none());
}

#[test]
fn an_empty_ring_still_sends_the_none_item_so_the_answer_is_honest() {
    let thinking = CapturingThinking::default();
    let mut app = app_with(&thinking).with_recent_turns();
    app.startup().expect("startup");
    chat_turn(&mut app, 61, "さっき何の話してたっけ？", 1_000);
    let request = last_request(&thinking);
    request.validate().expect("valid request");
    assert_eq!(recent_item(&request).as_deref(), Some("recent_turns: none"));
    let item = &request.curated_context[0];
    assert_eq!(item.source, ThinkingContextSource::RecentInteraction);
}

#[test]
fn the_ring_holds_only_the_performers_own_words_never_the_viewers() {
    let thinking = CapturingThinking::default();
    let mut app = app_with(&thinking).with_recent_turns();
    app.startup().expect("startup");
    chat_turn(&mut app, 62, "ZZVIEWERSECRETZZ", 1_000);
    chat_turn(&mut app, 63, "YYSECONDVIEWERYY", 2_000);
    let ring = app.recent_turns().expect("composed");
    assert!(
        !ring.is_empty(),
        "the first reply should have been recorded"
    );
    let request = last_request(&thinking);
    let item = recent_item(&request).expect("recent item");
    assert!(item.contains("chat_reply: "));
    for viewer in ["ZZVIEWERSECRETZZ", "YYSECONDVIEWERYY"] {
        assert!(!item.contains(viewer));
    }
}

fn chat_turn_as<R: RoutePlanner>(
    app: &mut ProductionApp<R>,
    sequence: u64,
    actor: &str,
    text: &str,
    now_ms: u64,
) {
    let mut event = chat_event(sequence);
    event.actor_id = Some(actor.to_owned());
    event.payload.insert("text".to_owned(), json!(text));
    let raw = serde_json::to_vec(&event).expect("event json");
    app.process_content_bytes(&raw, now_ms, sequence)
        .expect("generation submission");
    wait_for_generation_completion(app, now_ms);
}

fn items_with(request: &ThinkingRequest, label: &str) -> Vec<String> {
    request
        .curated_context
        .iter()
        .filter(|item| item.text.starts_with(label))
        .map(|item| item.text.clone())
        .collect()
}

#[test]
fn a_pointing_back_comment_gets_labelled_turns_and_candidates_without_any_actor_id() {
    let thinking = CapturingThinking::default();
    let mut app = app_with(&thinking).with_recent_turns();
    app.startup().expect("startup");
    chat_turn_as(&mut app, 70, "viewer:first", "冬の食べ物は？", 1_000);
    chat_turn_as(&mut app, 71, "viewer:second", "お菓子は？", 20_000);
    chat_turn_as(&mut app, 72, "viewer:second", "私も同じ質問", 40_000);
    let request = last_request(&thinking);
    request.validate().expect("valid request");
    let ring = items_with(&request, "recent_turns:").remove(0);
    assert!(ring.contains("T1 a chat_reply: ") && ring.contains("T2 b chat_reply: "));
    let pick = items_with(&request, "thread_candidates:").remove(0);
    // The asking viewer is b; the other viewer's turn comes first.
    assert!(
        pick.starts_with("thread_candidates:\nrequester: b\nintent: same_question\nT1: "),
        "{pick}"
    );
    for item in &request.curated_context {
        assert_eq!(item.source, ThinkingContextSource::RecentInteraction);
        assert_ne!(item.trust_level, aivtuber_domain::TrustLevel::Trusted);
        for secret in ["viewer:", "first", "second", "evt-7"] {
            assert!(!item.text.contains(secret), "{secret} in {}", item.text);
        }
    }
}

#[test]
fn a_comment_that_does_not_point_back_gets_the_ring_but_no_candidates() {
    let thinking = CapturingThinking::default();
    let mut app = app_with(&thinking).with_recent_turns();
    app.startup().expect("startup");
    chat_turn_as(&mut app, 73, "viewer:first", "こんにちは", 1_000);
    chat_turn_as(&mut app, 74, "viewer:first", "今日は暑いですね", 20_000);
    let request = last_request(&thinking);
    assert_eq!(items_with(&request, "recent_turns:").len(), 1);
    assert!(items_with(&request, "thread_candidates:").is_empty());
}

#[test]
fn the_viewers_self_erase_drops_their_turns_from_the_ring() {
    let thinking = CapturingThinking::default();
    let mut app = app_with(&thinking).with_recent_turns();
    app.startup().expect("startup");
    chat_turn_as(&mut app, 75, "viewer:first", "冬の食べ物は？", 1_000);
    chat_turn_as(&mut app, 76, "viewer:second", "お菓子は？", 20_000);
    assert_eq!(app.recent_turns().expect("composed").len(), 2);
    let mut erase = chat_event(77);
    erase.actor_id = Some("viewer:first".to_owned());
    erase.payload.insert("text".to_owned(), json!("!forgetme"));
    let raw = serde_json::to_vec(&erase).expect("event json");
    app.process_content_bytes(&raw, 30_000, 77).expect("erase");
    let ring = app.recent_turns().expect("composed");
    assert_eq!((ring.len(), ring.label_count()), (1, 1));
}

#[test]
fn a_request_that_cannot_hold_the_items_keeps_its_routed_form() {
    let mut route = FixedGenerateRoute {
        reply_context: ReflexContext::default(),
        fallback_variant_group: None,
    }
    .route(&chat_event(78))
    .expect("route");
    let PlaybackRoute::Generate(generation) = &mut route else {
        panic!("generate");
    };
    let thinking = &mut generation.thinking;
    thinking.input.text = "さっきの話".to_owned();
    for _ in 0..2 {
        thinking
            .curated_context
            .push(aivtuber_domain::ThinkingContent {
                source: ThinkingContextSource::OperatorCurated,
                event_id: None,
                event_kind: None,
                source_class: None,
                trust_level: aivtuber_domain::TrustLevel::Trusted,
                privacy: aivtuber_domain::PrivacyClass::Public,
                epistemic_class: None,
                text: "あ".repeat(1_360),
            });
    }
    thinking.validate().expect("valid before");
    let before = thinking.clone();
    let mut ring = crate::recent_turns::RecentTurns::default();
    ring.record("e1", crate::recent_turns::TurnKind::ChatReply, "冬の話", 1);
    let requester = crate::recent_turns::Requester {
        event_id: "evt-78",
        actor_key: Some("k"),
    };
    crate::recent_turns::attach_ring(&mut ring, thinking, &requester, 2);
    assert_eq!(*thinking, before);
}

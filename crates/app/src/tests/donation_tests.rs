//! Every donation gets a reaction (#632): the request carries the typed
//! amount, a donation without a comment is thanked aloud, a failed model still
//! reacts visibly, and a burst is answered one by one or counted.

use super::local_thinking_fallback_tests::{
    LocalRig, build_local_rig, local_rig_with_pack, play_out, refused_endpoint,
    wait_until_quiescent,
};
use super::*;
use aivtuber_domain::{DonationKind, EventKind, ThinkingRequest};
use aivtuber_generative::PhraseConfig;
use serde_json::json;

const THANKS: &str = "ありがとう";

/// Answers each request with a numbered thank-you and keeps the requests.
#[derive(Clone, Default)]
struct ThankingThinking {
    requests: Arc<Mutex<Vec<ThinkingRequest>>>,
}

impl ThinkingEngine for ThankingThinking {
    fn generate<'a>(&'a self, request: &'a ThinkingRequest) -> EngineFuture<'a, GeneratedReply> {
        Box::pin(async move {
            // Long enough that a line sent right after a donation always finds
            // its reply still being generated.
            std::thread::sleep(Duration::from_millis(40));
            let mut requests = self.requests.lock().expect("requests");
            requests.push(request.clone());
            Ok(GeneratedReply {
                text: format!("{THANKS}{}", requests.len()),
                usage: None,
            })
        })
    }

    fn identity(&self) -> BackendIdentity {
        BackendIdentity {
            name: "thanking".to_owned(),
            model_alias: Some("thanking".to_owned()),
            model_version: Some("1".to_owned()),
        }
    }
}

fn rig() -> (LocalRig, Arc<Mutex<Vec<ThinkingRequest>>>) {
    rig_with_mode(PhraseMode::Buffered)
}

fn rig_with_mode(mode: PhraseMode) -> (LocalRig, Arc<Mutex<Vec<ThinkingRequest>>>) {
    let thinking = ThankingThinking::default();
    let requests = Arc::clone(&thinking.requests);
    let tts = MockTts::default();
    let texts = Arc::clone(&tts.texts);
    let rig = build_local_rig(
        thinking,
        tts,
        texts,
        mode,
        &pack_root().join("descriptors"),
        SecretRedactor::default(),
    );
    (rig, requests)
}

fn donate(rig: &mut LocalRig, id: u64, kind: &str, message: &str, at_ms: u64) {
    let mut event = chat_event(id);
    event.kind = EventKind::ChatDonation;
    event.source_class = SourceClass::Donation;
    event.payload = BTreeMap::from([
        ("amount".to_owned(), json!(1000.0)),
        ("currency".to_owned(), json!("JPY")),
        ("paid_kind".to_owned(), json!(kind)),
        ("message".to_owned(), json!(message)),
    ]);
    let raw = serde_json::to_vec(&event).expect("event json");
    let outcome = rig
        .app
        .process_content_bytes(&raw, at_ms, id)
        .expect("donation");
    assert_eq!(outcome.admission, ContentAdmitDecision::Queued);
}

/// Turn the daemon's loop over logical time until every donation has ended.
fn run_until_idle(rig: &mut LocalRig, from_ms: u64) -> u64 {
    let mut now_ms = from_ms;
    let give_up = Instant::now() + Duration::from_secs(20);
    loop {
        rig.app
            .service_donations(now_ms, now_ms)
            .expect("donation dispatch");
        rig.app.tick(now_ms);
        let generating = !rig
            .app
            .generation_execution_snapshot()
            .expect("snapshot")
            .is_quiescent();
        if generating {
            // The provider runs in real time; logical time waits for it.
            std::thread::sleep(Duration::from_millis(1));
        } else {
            let speaking = rig.app.performer().scheduler().items().iter().any(|item| {
                matches!(
                    item.status,
                    aivtuber_scheduler::Status::Queued | aivtuber_scheduler::Status::Playing
                )
            });
            let metrics = rig.app.donation_metrics();
            if !speaking && metrics.waiting + metrics.in_progress == 0 {
                return now_ms;
            }
            now_ms += 50;
        }
        assert!(Instant::now() < give_up, "donations did not finish");
    }
}

fn spoken(rig: &LocalRig) -> Vec<String> {
    rig.tts_calls.lock().expect("tts").clone()
}

#[test]
fn a_super_chat_with_or_without_a_comment_and_a_sticker_are_thanked_aloud() {
    for (kind, message, expected, has_comment) in [
        ("super_chat", "がんばって", DonationKind::SuperChat, true),
        ("super_chat", "", DonationKind::SuperChat, false),
        ("super_sticker", "A cat", DonationKind::SuperSticker, false),
    ] {
        let (mut rig, requests) = rig();
        donate(&mut rig, 1, kind, message, 0);
        wait_until_quiescent(&mut rig.app);
        assert_eq!(spoken(&rig), [format!("{THANKS}1")], "{kind} {message:?}");
        let requests = requests.lock().expect("requests");
        let donation = requests[0].donation.as_ref().expect("donation");
        assert_eq!(donation.kind, expected);
        assert_eq!(donation.amount.as_deref(), Some("1000"));
        assert_eq!(donation.currency.as_deref(), Some("JPY"));
        assert_eq!(donation.has_comment, has_comment);
    }
}

#[test]
fn a_burst_of_donations_is_thanked_one_by_one_in_order() {
    for mode in [
        PhraseMode::Buffered,
        PhraseMode::Phrased(PhraseConfig::default()),
    ] {
        let (mut rig, requests) = rig_with_mode(mode);
        for id in 1..=5 {
            donate(&mut rig, id, "super_chat", &format!("コメント{id}"), id);
        }
        assert_eq!(rig.app.donation_metrics().queued, 4);
        run_until_idle(&mut rig, 10);

        let comments: Vec<String> = requests
            .lock()
            .expect("requests")
            .iter()
            .map(|request| request.input.text.clone())
            .collect();
        let expected: Vec<String> = (1..=5).map(|id| format!("コメント{id}")).collect();
        assert_eq!(comments, expected);
        assert_eq!(spoken(&rig).len(), 5);
        assert_eq!(rig.app.generation_fallback_counts().superseded, 0);
        let metrics = rig.app.donation_metrics();
        assert_eq!((metrics.received, metrics.answered), (5, 5));
        assert_eq!(metrics.lost(), 0);
    }
}

#[test]
fn a_flood_of_donations_stays_bounded_and_every_one_is_accounted() {
    let (mut rig, _) = rig();
    let flood = DONATION_QUEUE_CAPACITY as u64 + 4;
    for id in 1..=flood {
        donate(&mut rig, id, "super_chat", "", id);
        assert!(rig.app.donation_metrics().waiting <= DONATION_QUEUE_CAPACITY);
    }
    let metrics = rig.app.donation_metrics();
    assert_eq!(metrics.received, flood);
    assert_eq!(metrics.dropped_full, 3);

    // Far past the longest wait: the rest expires, counted, and nobody is
    // thanked minutes late.
    rig.app
        .service_donations(flood + DONATION_MAX_WAIT_MS + 1, 1)
        .expect("expiry");
    let metrics = rig.app.donation_metrics();
    assert_eq!(metrics.waiting, 0);
    assert_eq!(metrics.expired, DONATION_QUEUE_CAPACITY as u64);
    assert_eq!(metrics.in_progress, 1);
    assert_eq!(metrics.lost() + 1, metrics.received);
}

#[test]
fn an_operator_stop_empties_the_donation_queue() {
    let (mut rig, requests) = rig();
    for id in 1..=3 {
        donate(&mut rig, id, "super_chat", "", id);
    }
    rig.app
        .handle_control(
            &super::chat_burst_tests::command(Capability::PerformerStop, "performer.stop"),
            5,
        )
        .expect("operator stop");
    let metrics = rig.app.donation_metrics();
    assert_eq!(
        (metrics.waiting, metrics.in_progress, metrics.cancelled),
        (0, 0, 3)
    );
    run_until_idle(&mut rig, 10);
    assert!(requests.lock().expect("requests").len() <= 1);
}

#[test]
fn a_failed_model_still_reacts_to_a_donation() {
    let mut rig = local_rig_with_pack(
        refused_endpoint(),
        Duration::from_secs(2),
        PhraseMode::Buffered,
        &pack_root().join("descriptors"),
    );
    donate(&mut rig, 1, "super_chat", "", 0);
    wait_until_quiescent(&mut rig.app);
    let asset = rig
        .app
        .performer()
        .scheduler()
        .items()
        .last()
        .expect("a scheduled reaction")
        .plan
        .asset_id
        .clone();
    assert!(asset.starts_with("crowd.celebration."), "{asset}");
    play_out(&mut rig.app);
    assert!(!rig.avatar.lock().expect("avatar").is_empty());
    assert_eq!(rig.app.generation_fallback_counts().visible, 1);
}

/// One content line of `kind` through the ordinary ingress.
fn say(rig: &mut LocalRig, id: u64, kind: EventKind, text: &str, at_ms: u64) {
    let mut event = chat_event(id);
    event.kind = kind;
    if kind == EventKind::SpeechInput {
        event.source_class = SourceClass::Speech;
    }
    event.payload = BTreeMap::from([("text".to_owned(), json!(text))]);
    let raw = serde_json::to_vec(&event).expect("event json");
    let outcome = rig
        .app
        .process_content_bytes(&raw, at_ms, id)
        .expect("content");
    assert_eq!(outcome.admission, ContentAdmitDecision::Queued);
}

fn asked(requests: &Arc<Mutex<Vec<ThinkingRequest>>>) -> Vec<String> {
    requests
        .lock()
        .expect("requests")
        .iter()
        .map(|request| request.input.text.clone())
        .collect()
}

#[test]
fn a_thank_you_replaced_before_it_was_heard_is_given_later() {
    // The streamer's own speech, and chat without the burst lane, take the one
    // generation slot from a donation that is still being generated.
    for kind in [EventKind::SpeechInput, EventKind::ChatMessage] {
        for mode in [
            PhraseMode::Buffered,
            PhraseMode::Phrased(PhraseConfig::default()),
        ] {
            let (mut rig, requests) = rig_with_mode(mode);
            donate(&mut rig, 1, "super_chat", "応援", 0);
            say(&mut rig, 2, kind, "ところで", 1);
            run_until_idle(&mut rig, 2);
            assert_eq!(asked(&requests).last().expect("asked"), "応援", "{kind:?}");
            let metrics = rig.app.donation_metrics();
            assert_eq!((metrics.retried, metrics.answered), (1, 1), "{kind:?}");
            assert_eq!(metrics.lost(), 0);
            // The line that replaced it was answered too, not cut off in turn.
            assert_eq!(spoken(&rig).len(), 2, "{kind:?}");
            assert_eq!(rig.app.generation_fallback_counts().superseded, 1);
        }
    }
}

#[test]
fn a_donation_replaced_twice_is_counted_as_unanswered() {
    let (mut rig, _) = rig();
    donate(&mut rig, 1, "super_chat", "", 0);
    say(&mut rig, 2, EventKind::SpeechInput, "一回目", 1);
    let give_up = Instant::now() + Duration::from_secs(20);
    // Turn the loop until the retry is in flight, then speak over it again.
    let mut now_ms = 2;
    while rig.app.donation_metrics().retried == 0 || rig.app.donation_metrics().in_progress == 0 {
        rig.app.tick(now_ms);
        rig.app.service_donations(now_ms, 7).expect("retry");
        now_ms += 1;
        std::thread::sleep(Duration::from_millis(1));
        assert!(Instant::now() < give_up, "no retry");
    }
    say(&mut rig, 3, EventKind::SpeechInput, "二回目", now_ms);
    run_until_idle(&mut rig, now_ms + 1);
    let metrics = rig.app.donation_metrics();
    assert_eq!((metrics.answered, metrics.unanswered), (0, 1));
    assert_eq!(metrics.lost(), 1);
}

#[test]
fn donations_are_accounted_when_the_operator_mutes() {
    let (mut rig, requests) = rig();
    // The first is being generated when the operator mutes; mute is final
    // until a restart, so neither can be thanked aloud.
    donate(&mut rig, 1, "super_chat", "一", 0);
    let mute = super::chat_burst_tests::command(Capability::PerformerMute, "performer.mute");
    rig.app.handle_control(&mute, 1).expect("mute");
    donate(&mut rig, 2, "super_chat", "二", 2);
    wait_until_quiescent(&mut rig.app);
    rig.app.service_donations(3, 3).expect("muted");
    // The mute may cancel the first before its worker even starts.
    assert!(!asked(&requests).contains(&"二".to_owned()));
    assert_eq!(rig.app.donation_metrics().waiting, 2);

    rig.app
        .service_donations(DONATION_MAX_WAIT_MS + 3, 4)
        .expect("expiry");
    let metrics = rig.app.donation_metrics();
    assert_eq!((metrics.answered, metrics.expired), (0, 2));
}

#[test]
fn a_new_donation_never_overtakes_a_waiting_one() {
    let (mut rig, requests) = rig();
    for id in 1..=2 {
        donate(&mut rig, id, "super_chat", &format!("{id}"), 0);
    }
    // The first reply ends completely; nobody has served the queue yet.
    wait_until_quiescent(&mut rig.app);
    for now_ms in (0..30_000).step_by(50) {
        rig.app.tick(now_ms);
    }
    donate(&mut rig, 3, "super_chat", "3", 30_000);
    run_until_idle(&mut rig, 30_001);
    assert_eq!(asked(&requests), ["1", "2", "3"]);
}

#[test]
fn a_viewer_erase_removes_their_waiting_donation() {
    let (mut rig, requests) = rig();
    donate(&mut rig, 1, "super_chat", "先のコメント", 0);
    donate(&mut rig, 2, "super_chat", "消してほしい", 1);
    say(&mut rig, 3, EventKind::ChatMessage, "!forgetme", 2);
    let metrics = rig.app.donation_metrics();
    assert_eq!((metrics.waiting, metrics.erased), (0, 1));
    run_until_idle(&mut rig, 3);
    assert_eq!(asked(&requests), ["先のコメント"]);
}

#[test]
fn a_waiting_donation_passes_the_content_gate_again() {
    let (mut rig, requests) = rig();
    donate(&mut rig, 1, "super_chat", "一", 0);
    donate(&mut rig, 2, "super_chat", "二", 1);
    rig.app
        .security
        .set_ingress_policy(aivtuber_runtime::IngressPolicy::new(
            aivtuber_domain::TrustLevel::Untrusted,
            &[SourceClass::PublicChat],
        ));
    run_until_idle(&mut rig, 2);
    assert_eq!(asked(&requests), ["一"]);
    assert_eq!(rig.app.donation_metrics().refused, 1);
}

#[test]
fn with_the_burst_lane_chat_yields_to_a_waiting_donation() {
    let (mut rig, requests) = rig();
    rig.app = rig
        .app
        .with_chat_burst(ChatBurstConfig::default())
        .expect("burst lane");
    donate(&mut rig, 1, "super_chat", "一", 0);
    donate(&mut rig, 2, "super_chat", "二", 1);
    wait_until_quiescent(&mut rig.app);
    for now_ms in (0..30_000).step_by(50) {
        rig.app.tick(now_ms);
    }
    // The performer is free, but the second donation is still waiting.
    say(&mut rig, 3, EventKind::ChatMessage, "こんにちは", 30_000);
    assert_eq!(asked(&requests), ["一"]);
    run_until_idle(&mut rig, 30_001);
    assert_eq!(asked(&requests), ["一", "二"]);
    assert_eq!(rig.app.generation_fallback_counts().superseded, 0);
}

#[test]
fn a_pack_without_thank_you_lines_still_reacts() {
    let pack = std::env::temp_dir().join(format!("aivtuber-632-pack-{}", std::process::id()));
    std::fs::create_dir_all(&pack).expect("temp pack");
    for entry in std::fs::read_dir(pack_root().join("descriptors")).expect("descriptors") {
        let path = entry.expect("entry").path();
        let name = path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        if !name.starts_with("crowd-celebration") {
            std::fs::copy(&path, pack.join(&name)).expect("copy descriptor");
        }
    }
    let mut rig = local_rig_with_pack(
        refused_endpoint(),
        Duration::from_secs(2),
        PhraseMode::Buffered,
        &pack,
    );
    donate(&mut rig, 1, "super_chat", "", 0);
    wait_until_quiescent(&mut rig.app);
    let _ = std::fs::remove_dir_all(&pack);
    assert_eq!(rig.app.generation_fallback_counts().visible, 1);
    assert_eq!(rig.app.donation_metrics().answered, 1);
}

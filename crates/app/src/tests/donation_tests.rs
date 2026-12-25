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
            if !speaking && rig.app.donation_metrics().waiting == 0 {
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
        assert_eq!((metrics.received, metrics.lost()), (5, 0));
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
    assert_eq!((metrics.waiting, metrics.cancelled), (0, 2));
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

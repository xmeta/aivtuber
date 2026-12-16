//! The thinking cue while a reply is generated (issue #82 S1): the app-level
//! behavior on logical time with recording outputs. The state machine's own
//! arithmetic is covered in `thinking_cue.rs`; the idle-initiative exclusion
//! is in `initiative_tests.rs`.
//!
//! Thinking is held on a gate, so "the model is still working" is a fact of
//! the test, not a sleep; the clock the cue sees is the logical `now_ms`
//! passed to `tick`.

use super::local_thinking_fallback_tests::{
    LocalRig, both_modes, local_rig_with_engines, submit_free_text_line,
};
use super::*;
use crate::thinking_cue::{CUE_GAZE, DEFAULT_THRESHOLD_MS, REST_GAZE};

const REPLY: &str = "今日は来てくれてありがとう。";

/// Let the generation finish and play the reply out, on a logical clock that
/// only moves forward from `from_ms` (the cue's own clock).
fn settle(rig: &mut LocalRig, from_ms: u64) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        rig.app.tick(from_ms);
        let snapshot = rig
            .app
            .generation_execution_snapshot()
            .expect("generation execution snapshot");
        let active = rig
            .app
            .generation_cancellation_registry()
            .and_then(|registry| registry.active_event_id());
        if active.is_none() && snapshot.is_quiescent() {
            break;
        }
        assert!(Instant::now() < deadline, "generation did not quiesce");
        std::thread::sleep(Duration::from_millis(2));
    }
    for now_ms in (from_ms..=from_ms + 1_500).step_by(10) {
        rig.app.tick(now_ms);
    }
}

fn rig(mode: PhraseMode) -> (LocalRig, Arc<BlockingGate>) {
    rig_with_deadline(mode, None)
}

fn rig_with_deadline(mode: PhraseMode, deadline_ms: Option<u64>) -> (LocalRig, Arc<BlockingGate>) {
    let gate = Arc::new(BlockingGate::default());
    let mut rig = local_rig_with_engines(
        BlockingThinking {
            gate: Arc::clone(&gate),
            reply: REPLY.to_owned(),
        },
        MockTts::default(),
        mode,
    );
    if let Some(conversation_ms) = deadline_ms {
        rig.app = rig
            .app
            .with_interaction_deadline_policy(InteractionDeadlinePolicy {
                conversation_ms,
                ..InteractionDeadlinePolicy::default()
            })
            .expect("deadline policy");
    }
    rig.app = rig
        .app
        .with_thinking_cue(DEFAULT_THRESHOLD_MS)
        .expect("threshold in bounds");
    (rig, gate)
}

/// `(target, generation)` of every gaze command the avatar received, in order.
fn gazes(rig: &LocalRig) -> Vec<(String, u64)> {
    rig.avatar
        .lock()
        .expect("avatar log")
        .iter()
        .filter_map(|command| match command {
            AvatarPlaybackCommand::Gaze {
                target, generation, ..
            } => Some((target.clone(), *generation)),
            _ => None,
        })
        .collect()
}

/// The cue's own gaze commands: host-direct, so generation 0.
fn cue_gazes(rig: &LocalRig) -> Vec<String> {
    gazes(rig)
        .into_iter()
        .filter(|(_, generation)| *generation == 0)
        .map(|(target, _)| target)
        .collect()
}

fn status(rig: &LocalRig) -> crate::ThinkingCueStatus {
    rig.app.thinking_cue_status().expect("cue composed")
}

fn control(action: &str, capability: Capability) -> AuthenticatedControlCommand {
    LocalControlIngress::new(
        "local-test",
        "operator:test",
        AuthorizationMethod::OperatorHotkey,
        BTreeSet::from([capability]),
        ControlSecret::new([0x52_u8; 32]),
    )
    .expect("control ingress")
    .authenticate(
        OperatorCommandInput {
            event_id: format!("evt-{action}"),
            correlation_id: format!("corr-{action}"),
            sequence: 98,
            observed_at: "2026-09-24T00:00:00Z".to_owned(),
            action: action.to_owned(),
            payload: BTreeMap::new(),
        },
        &[0x52_u8; 32],
    )
    .expect("authenticated control")
}

#[test]
fn a_reply_faster_than_the_threshold_shows_no_cue_and_is_unchanged() {
    for mode in both_modes() {
        let (mut rig, gate) = rig(mode);
        submit_free_text_line(&mut rig, 1);
        gate.wait_until_entered();
        rig.app.tick(DEFAULT_THRESHOLD_MS - 1);
        gate.release();
        settle(&mut rig, DEFAULT_THRESHOLD_MS - 1);

        assert!(cue_gazes(&rig).is_empty(), "{:?}", gazes(&rig));
        let status = status(&rig);
        assert_eq!((status.replies, status.shown, status.not_needed), (1, 0, 1));
        // The reply spoke as it always does.
        assert!(!rig.audio.lock().expect("audio log").is_empty());
    }
}

#[test]
fn a_slow_reply_shows_one_cue_and_the_first_phrase_ends_it_without_delaying_the_reply() {
    for mode in both_modes() {
        let (mut rig, gate) = rig(mode);
        submit_free_text_line(&mut rig, 1);
        gate.wait_until_entered();

        // Nothing before the threshold, one cue at it, never a second.
        rig.app.tick(DEFAULT_THRESHOLD_MS - 1);
        assert!(cue_gazes(&rig).is_empty());
        rig.app.tick(DEFAULT_THRESHOLD_MS);
        assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()]);
        for now in [2_300, 3_000, 6_000] {
            rig.app.tick(now);
        }
        assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()]);
        // Nothing was spoken or scheduled for the cue.
        assert!(rig.audio.lock().expect("audio log").is_empty());
        assert!(rig.app.performer().scheduler().items().is_empty());

        gate.release();
        settle(&mut rig, 6_000);

        // Restored exactly once, before any command of the reply.
        assert_eq!(
            cue_gazes(&rig),
            vec![CUE_GAZE.to_owned(), REST_GAZE.to_owned()]
        );
        let log = rig.avatar.lock().expect("avatar log").clone();
        let restore = log
            .iter()
            .position(|command| {
                matches!(command, AvatarPlaybackCommand::Gaze { target, generation: 0, .. }
                    if target == REST_GAZE)
            })
            .expect("restore");
        let reply_command = log
            .iter()
            .position(|command| {
                !matches!(command, AvatarPlaybackCommand::Gaze { generation: 0, .. })
            })
            .expect("the reply reaches the avatar");
        assert!(restore < reply_command, "{log:?}");
        // The reply itself is spoken, and its source event is a normal reply.
        assert!(!rig.audio.lock().expect("audio log").is_empty());
        let status = status(&rig);
        assert_eq!((status.replies, status.shown), (1, 1));
        assert_eq!(status.ended_first_phrase + status.ended_generation_over, 1);
    }
}

#[test]
fn a_failed_generation_restores_the_gaze_before_the_fallback() {
    for mode in both_modes() {
        // The gate is never released: the stub times out after its own bound,
        // which is a provider failure the pipeline answers with a fallback.
        // With and without a short interaction deadline: a provider failure
        // and a deadline timeout both end in a fallback.
        for deadline_ms in [None, Some(300)] {
            let (mut rig, gate) = rig_with_deadline(mode, deadline_ms);
            submit_free_text_line(&mut rig, 1);
            gate.wait_until_entered();
            rig.app.tick(DEFAULT_THRESHOLD_MS);
            assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()]);

            settle(&mut rig, DEFAULT_THRESHOLD_MS);

            assert_eq!(
                cue_gazes(&rig),
                vec![CUE_GAZE.to_owned(), REST_GAZE.to_owned()],
                "{deadline_ms:?}"
            );
            let status = status(&rig);
            assert_eq!(
                (status.shown, status.ended_generation_over),
                (1, 1),
                "{deadline_ms:?}"
            );
            assert!(rig.audio.lock().expect("audio log").is_empty());
        }
    }
}

#[test]
fn operator_stop_and_mute_end_the_cue_through_the_reset_alone() {
    for (action, capability) in [
        ("performer.stop", Capability::PerformerStop),
        ("performer.mute", Capability::PerformerMute),
    ] {
        let (mut rig, gate) = rig(PhraseMode::Buffered);
        submit_free_text_line(&mut rig, 1);
        gate.wait_until_entered();
        rig.app.tick(DEFAULT_THRESHOLD_MS);
        assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()]);

        rig.app
            .handle_control(&control(action, capability), 3_000)
            .expect("control");
        gate.release();
        settle(&mut rig, 3_000);

        // The reset neutralised the avatar; no second restore, no new cue.
        assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()], "{action}");
        assert!(
            rig.avatar
                .lock()
                .expect("avatar log")
                .iter()
                .any(|command| matches!(command, AvatarPlaybackCommand::Reset { .. })),
            "{action}"
        );
        let status = status(&rig);
        assert_eq!((status.shown, status.ended_reset), (1, 1), "{action}");
    }
}

#[test]
fn a_newer_line_restores_the_older_cue_and_the_new_reply_gets_its_own_threshold() {
    let (mut rig, gate) = rig(PhraseMode::Buffered);
    submit_free_text_line(&mut rig, 1);
    gate.wait_until_entered();
    rig.app.tick(DEFAULT_THRESHOLD_MS);
    assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()]);

    // A second line supersedes the first one while it is still generating.
    let mut event = chat_event(2);
    event.payload = BTreeMap::from([
        ("text".to_owned(), json!("もう一つ聞いてもいい？")),
        ("language".to_owned(), json!("ja")),
    ]);
    let raw = serde_json::to_vec(&event).expect("event json");
    let at_ms = DEFAULT_THRESHOLD_MS + 500;
    rig.app
        .process_content_bytes(&raw, at_ms, 2)
        .expect("second submission");
    let status = status(&rig);
    // Superseded: the first cue was restored by the new dispatch.
    assert_eq!(status.replies, 2);
    assert_eq!(
        cue_gazes(&rig),
        vec![CUE_GAZE.to_owned(), REST_GAZE.to_owned()]
    );
    assert_eq!(status.ended_superseded, 1);
    // The new reply waits for its own threshold from its own dispatch time.
    rig.app.tick(at_ms + DEFAULT_THRESHOLD_MS - 1);
    assert_eq!(cue_gazes(&rig).len(), 2);
    rig.app.tick(at_ms + DEFAULT_THRESHOLD_MS);
    assert_eq!(cue_gazes(&rig).len(), 3);
    gate.release();
    settle(&mut rig, at_ms + DEFAULT_THRESHOLD_MS);
}

#[test]
fn a_cancelled_generation_ends_the_cue_before_its_worker_returns() {
    let (mut rig, gate) = rig(PhraseMode::Buffered);
    submit_free_text_line(&mut rig, 1);
    gate.wait_until_entered();
    rig.app.tick(DEFAULT_THRESHOLD_MS);
    assert_eq!(cue_gazes(&rig), vec![CUE_GAZE.to_owned()]);

    // A cancel with no avatar reset and no newer dispatch (nothing was
    // playing), while the worker is still blocked.
    assert!(
        rig.app
            .generation_cancellation_registry()
            .expect("registry")
            .cancel_active()
    );
    rig.app.tick(DEFAULT_THRESHOLD_MS + 100);
    assert_eq!(
        cue_gazes(&rig),
        vec![CUE_GAZE.to_owned(), REST_GAZE.to_owned()]
    );
    assert_eq!(status(&rig).ended_generation_over, 1);
    gate.release();
    settle(&mut rig, DEFAULT_THRESHOLD_MS + 200);
    assert_eq!(cue_gazes(&rig).len(), 2, "no second cue for the reply");
}

/// "No change to reply timing or the audio path": the same scripted ticks with
/// and without the cue leave identical audio, scheduler and reply avatar
/// commands; the only difference is the cue's own generation-0 gazes.
#[test]
fn the_cue_changes_neither_the_audio_nor_the_reply() {
    fn scenario(mode: PhraseMode, cue: bool) -> (String, String, String, usize) {
        let (mut rig, gate) = rig(mode);
        if !cue {
            rig.app = rig.app.without_thinking_cue_for_test();
        }
        submit_free_text_line(&mut rig, 1);
        gate.wait_until_entered();
        for now_ms in [1_000, DEFAULT_THRESHOLD_MS, 3_000, 4_000] {
            rig.app.tick(now_ms);
        }
        gate.release();
        settle(&mut rig, 4_000);
        let audio_log = rig.audio.lock().expect("audio log").clone();
        assert!(!audio_log.is_empty(), "the reply is spoken");
        let audio = format!("{audio_log:?}");
        let items = format!("{:?}", rig.app.performer().scheduler().items());
        let avatar = format!(
            "{:?}",
            rig.avatar
                .lock()
                .expect("avatar log")
                .iter()
                .filter(|command| !matches!(
                    command,
                    AvatarPlaybackCommand::Gaze { generation: 0, .. }
                ))
                .collect::<Vec<_>>()
        );
        (audio, items, avatar, cue_gazes(&rig).len())
    }
    for mode in both_modes() {
        let (audio, items, avatar, cued) = scenario(mode, true);
        let (audio_off, items_off, avatar_off, uncued) = scenario(mode, false);
        assert_eq!((cued, uncued), (2, 0));
        assert_eq!(audio, audio_off);
        assert_eq!(items, items_off);
        assert_eq!(avatar, avatar_off);
    }
}

#[test]
fn a_busy_performer_holds_the_cue_back() {
    use aivtuber_scheduler::{BlendChannel, PlannedPerformance, Priority};
    let (mut rig, gate) = rig(PhraseMode::Buffered);
    // Something is already speaking when the slow reply is dispatched.
    rig.app
        .performer_mut()
        .scheduler_mut()
        .schedule(PlannedPerformance {
            event_id: "evt-earlier".to_owned(),
            asset_id: "asset.earlier".to_owned(),
            priority: Priority::Conversation,
            interruptible: true,
            interrupt_points_ms: vec![10_000],
            start_at_ms: 0,
            duration_ms: 10_000,
            generation: 0,
            exclusive: false,
            channels: BTreeSet::from([BlendChannel::Audio]),
        })
        .expect("schedule");
    submit_free_text_line(&mut rig, 1);
    gate.wait_until_entered();
    rig.app.tick(DEFAULT_THRESHOLD_MS + 1_000);
    assert!(
        cue_gazes(&rig).is_empty(),
        "the viewer is not waiting on silence"
    );
    gate.release();
    settle(&mut rig, DEFAULT_THRESHOLD_MS + 1_000);
}

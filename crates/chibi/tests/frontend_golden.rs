//! The Rust front end agrees with upstream chibi-runtime's `js/frontend.js` (vectors from `fixtures/make-golden.mjs`).

use aivtuber_chibi::{Frontend, finished, sentences, shorter};
use serde_json::Value;

fn golden() -> Value {
    serde_json::from_str(include_str!("fixtures/frontend-golden.json")).unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    let items = value.as_array().unwrap();
    items
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

fn numbers(value: &Value) -> Vec<usize> {
    let items = value.as_array().unwrap();
    items.iter().map(|n| n.as_u64().unwrap() as usize).collect()
}

#[test]
fn layer_one_becomes_the_same_ids_and_pitch_marks_as_upstream() {
    let golden = golden();
    let frontend = Frontend::new(
        &strings(&golden["symbols"]),
        golden["pitch_values"].as_u64().unwrap() as usize,
    );
    let layers = golden["layers"].as_array().unwrap();
    assert!(layers.len() >= 400);
    let mut devoiced = 0;
    for case in layers {
        let layer = strings(&case["layer"]);
        let pitch: Vec<u8> = numbers(&case["pitch"]).iter().map(|&p| p as u8).collect();
        let got = frontend.from_layer1(&layer, &pitch);
        if case["ids"].is_null() {
            assert_eq!(got, None, "{layer:?}");
            continue;
        }
        let got = got.unwrap();
        assert_eq!(got.ids, numbers(&case["ids"]), "{layer:?} {pitch:?}");
        assert_eq!(got.stress, numbers(&case["stress"]), "{layer:?} {pitch:?}");
        // Ids 13..=17 are the devoiced vowels: the vectors must exercise the rule.
        devoiced += usize::from(got.ids.iter().any(|id| (13..=17).contains(id)));
    }
    assert!(devoiced > 50, "only {devoiced} cases devoice a vowel");
}

#[test]
fn text_splits_as_upstream_splits_it() {
    for case in golden()["texts"].as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        assert_eq!(
            finished(text),
            case["finished"].as_str().unwrap(),
            "{text:?}"
        );
        assert_eq!(
            sentences(&finished(text)),
            strings(&case["sentences"]),
            "{text:?}"
        );
        assert_eq!(shorter(text), strings(&case["shorter"]), "{text:?}");
    }
}

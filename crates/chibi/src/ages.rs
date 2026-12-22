//! chibi-yomi misreads the age 20 before 歳 or 才 (issue #619: `20歳` is read ハジッサイ, ハジュッサイ or ハッサイ,
//! by weights and context). It is spelled out in kana before the model reads it. Measured, the other ages and the
//! common counters are read correctly, `二十歳` is read はたち, and Mecari reads `20歳` as written, so nothing else is
//! rewritten and Mecari's text is left alone.
use std::borrow::Cow;

const READING: &str = "ニジュッサイ";
/// What makes a `20` or `二十` before it part of a larger or a decimal number.
const NUMBER: &str = "0123456789.,〇一二三四五六七八九十百千万億兆";
/// What makes 歳 or 才 after it the start of another word (歳月, 歳暮, 才能).
const WORD: &str = "月暮能";

/// `text` (in NFKC) with each `20歳`, `20才` and `二十才` (one space after `20` allowed) in kana.
pub fn spell_twenty(text: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    for (at, _) in text.char_indices() {
        let rest = &text[at..];
        let counter = if let Some(after) = rest.strip_prefix("20") {
            let after = after.strip_prefix(' ').unwrap_or(after);
            after.strip_prefix(['歳', '才'])
        } else {
            rest.strip_prefix("二十才")
        };
        let Some(after) = counter else { continue };
        if text[..at].ends_with(|c| NUMBER.contains(c)) || after.starts_with(|c| WORD.contains(c)) {
            continue;
        }
        out.push_str(&text[copied..at]);
        out.push_str(READING);
        copied = text.len() - after.len();
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_age_twenty_is_spelled_out() {
        for (text, expected) in [
            ("20歳", "ニジュッサイ"),
            ("私は20才です。", "私はニジュッサイです。"),
            ("20 歳の誕生日", "ニジュッサイの誕生日"),
            ("私は二十才です。", "私はニジュッサイです。"),
            ("10歳と20歳と30歳", "10歳とニジュッサイと30歳"),
            ("20歳、20歳？", "ニジュッサイ、ニジュッサイ？"),
            (
                "20歳以上、20歳代、20歳児",
                "ニジュッサイ以上、ニジュッサイ代、ニジュッサイ児",
            ),
        ] {
            assert_eq!(spell_twenty(text), expected, "{text}");
        }
    }

    #[test]
    fn readings_that_are_already_right_are_left_as_written() {
        for text in [
            "二十歳になりました。",
            "百二十才と二百二十才",
            "1歳、8歳、10歳、30歳、100才",
            "120歳、220歳、1020歳",
            "1.20歳と1,020才",
            "20人、20本、20分、20日、20月、20代、20回",
            "20年の歳月",
            "20歳月と20才能",
            "20  歳",
            "歳20",
            "20",
            "",
        ] {
            assert!(
                matches!(spell_twenty(text), Cow::Borrowed(t) if t == text),
                "{text}"
            );
        }
    }
}

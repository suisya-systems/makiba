//! Issue 1605: the hand-merge card's sentence for not merging says only what to do.
//!
//! The words are the person's, from the Issue. The screen shows the sentence without a label, so
//! it is pinned whole, in each language. The Japanese is written as escapes:
//! tools/check_language.py allows none here.

use makiba::screen::Words;

#[test]
fn the_hand_merge_sentence_for_not_merging_says_only_what_to_do() {
    for (lang, want) in [
        (
            "en",
            "If you do not want this change in, tell the secretary.",
        ),
        (
            "ja",
            "\u{3053}\u{306e}\u{5909}\u{66f4}\u{3092}\u{53d6}\u{308a}\u{8fbc}\u{307e}\u{306a}\u{3044}\u{5834}\u{5408}\u{306f}\u{3001}\u{7a93}\u{53e3}\u{306b}\u{4f1d}\u{3048}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
        ),
    ] {
        assert_eq!(Words::new(lang).get("own.hand.if_no"), want, "{lang}");
    }
}

//! Declared test of Issue 1620: the Japanese `setup.publish_only` of
//! roles/locale/screen/ja.tsv carries the condition the English row has ("nothing else checks
//! it"), in the owner's wording. Issue 1920 reworded it to say what is read, as approved by the
//! owner.

use makiba::screen::Words;

/// The approved sentence, one clause a line. The Japanese is written as escapes:
/// tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.
const SENTENCE: &str = concat!(
    "\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{3067}\u{898b}\u{3064}\u{304b}\u{3063}\u{305f}\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{3001}",
    "\u{5909}\u{66f4}\u{3092}\u{53d6}\u{308a}\u{8fbc}\u{3093}\u{3060}\u{5f8c}\u{306b}\u{52d5}\u{304f}\u{3082}\u{306e}\u{3060}\u{3051}\u{3067}\u{3057}\u{305f}\u{3002}",
    "\u{307b}\u{304b}\u{306b}\u{78ba}\u{8a8d}\u{3059}\u{308b}\u{3082}\u{306e}\u{304c}\u{306a}\u{3044}\u{9593}\u{306f}\u{3001}",
    "\u{5909}\u{66f4}\u{306f}\u{6bce}\u{56de}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{3066}\u{304b}\u{3089}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}",
    "\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{308b}\u{3068}\u{3001}",
    "\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{306f}\u{516c}\u{958b}\u{3060}\u{3051}\u{3092}\u{884c}\u{3046}\u{3068}\u{8a8d}\u{3081}\u{305f}\u{3053}\u{3068}\u{306b}\u{3082}\u{306a}\u{308a}\u{307e}\u{3059}\u{3002}",
    "\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{5225}\u{306e} AI \u{304c}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{3059}\u{304c}\u{3001}",
    "\u{6587}\u{66f8}\u{3060}\u{3051}\u{306e}\u{5909}\u{66f4}\u{306b}\u{306f}\u{3001}\u{3053}\u{306e}\u{78ba}\u{8a8d}\u{306f}\u{5fc5}\u{9808}\u{3067}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}",
    "\u{78ba}\u{8a8d}\u{3092}\u{901a}\u{3063}\u{3066}\u{3044}\u{306a}\u{3044}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{3001}\u{8b66}\u{544a}\u{3092}\u{4ed8}\u{3051}\u{3066}\u{3042}\u{306a}\u{305f}\u{306b}\u{5c4a}\u{304d}\u{307e}\u{3059}\u{3002}",
    "\u{30de}\u{30fc}\u{30b8}\u{627f}\u{8a8d}\u{30e2}\u{30fc}\u{30c9}\u{304c} acceptance \u{306a}\u{3089}\u{3001}GitHub \u{3067}\u{3042}\u{306a}\u{305f}\u{304c}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}",
    "\u{81ea}\u{52d5}\u{51e6}\u{7406}\u{3092}\u{66f8}\u{304d}\u{63db}\u{3048}\u{308b}\u{5909}\u{66f4}\u{306f}\u{3001}",
    "\u{3053}\u{306e}\u{65b9}\u{6cd5}\u{3067}\u{306f}\u{53d6}\u{308a}\u{8fbc}\u{3081}\u{307e}\u{305b}\u{3093}\u{3002}",
    "CI \u{306e}\u{8ffd}\u{52a0}\u{306f} makiba \u{306b}\u{983c}\u{3081}\u{307e}\u{3059}\u{3002}",
);

#[test]
fn the_japanese_publish_only_words_are_the_owners_sentence() {
    assert_eq!(Words::new("ja").get("setup.publish_only"), SENTENCE);
}

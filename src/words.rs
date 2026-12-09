//! The wording tables `roles/locale/screen/<lang>.tsv` (docs/design/screen.md 2.2, 2.4), apart from
//! the screen's model so that the person's command can say a word (Issue 1537) without reaching
//! what the model uses. It names no other module.

const EN: &str = include_str!("../roles/locale/screen/en.tsv");
const JA: &str = include_str!("../roles/locale/screen/ja.tsv");
const DOCTOR_EN: &str = include_str!("../roles/locale/doctor/en.tsv");
const DOCTOR_JA: &str = include_str!("../roles/locale/doctor/ja.tsv");
const ANSWER_EN: &str = include_str!("../roles/locale/answer/en.tsv");
const ANSWER_JA: &str = include_str!("../roles/locale/answer/ja.tsv");

fn parse(text: &'static str) -> Vec<(&'static str, &'static str)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .collect()
}

/// The wording of one display language over English.
pub struct Words {
    /// The code asked for (Issue 1532: the screen picks an Issue's words by it).
    pub(crate) lang: String,
    chosen: Vec<(&'static str, &'static str)>,
    en: Vec<(&'static str, &'static str)>,
}

impl Words {
    /// `ja`: the Japanese table over English; any other code: English.
    pub fn new(lang: &str) -> Words {
        Words::of(lang, EN, JA)
    }

    /// The words of `makiba doctor` (Issue 1747), `roles/locale/doctor/<lang>.tsv`: not the
    /// screen's, which hold none of makiba's own terms.
    pub fn doctor(lang: &str) -> Words {
        Words::of(lang, DOCTOR_EN, DOCTOR_JA)
    }

    /// The words of `makiba answer` with no arguments (Issue 1764),
    /// `roles/locale/answer/<lang>.tsv`.
    pub fn answer(lang: &str) -> Words {
        Words::of(lang, ANSWER_EN, ANSWER_JA)
    }

    fn of(lang: &str, en: &'static str, ja: &'static str) -> Words {
        let chosen = if lang == "ja" { parse(ja) } else { Vec::new() };
        Words {
            lang: lang.to_string(),
            chosen,
            en: parse(en),
        }
    }

    /// The keys of the table of `lang` (English for any code but `ja`).
    pub fn keys(lang: &str) -> Vec<&'static str> {
        let t = if lang == "ja" { parse(JA) } else { parse(EN) };
        t.into_iter().map(|(k, _)| k).collect()
    }

    /// The wording of `key`: the chosen language's, else English, else the key itself.
    pub fn get(&self, key: &str) -> String {
        self.chosen
            .iter()
            .chain(self.en.iter())
            .find(|(k, _)| *k == key)
            .map_or_else(|| key.to_string(), |(_, t)| t.to_string())
    }

    /// `get(key)` with each `{name}` replaced by its value.
    pub fn fill(&self, key: &str, vals: &[(&str, String)]) -> String {
        let mut s = self.get(key);
        for (name, v) in vals {
            s = s.replace(&format!("{{{name}}}"), v);
        }
        s
    }
}

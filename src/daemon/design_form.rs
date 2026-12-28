//! The form of a design note (Issue 2875): `review` with kind design refuses, before a round is
//! spent, a note that lacks a part of it, and the refusal states each missing part in full, so
//! that a worker mends the note from the refusal alone. The worker's rules do not spell the form.
//!
//! Only that a part is there in its form is judged here; whether the cut or the list is right
//! stays with the reader and the person. Each part is one strict accepted form, not a reading of
//! Markdown: anything else is refused with the form.

use super::design_approval::{
    ENTRY_WORDS_TEST, NO_PENDING_WRITER, SCREEN_WORDS, entry_words_missing, files_of,
};
use std::path::Path;

/// The form of the list of files (`files_of`).
const FILES: &str = "`Files:`: every file the change will add or change, once: a line `Files:` alone (one such line in the whole note), then one line `- <path>` per file (repository-relative, with no backticks, spaces or remarks; a folder as `<dir>/`), then a blank line.";

/// The form of the section Cut (`has_cut`), with the signals the design reader is given too.
fn cut() -> String {
    format!(
        "Cut: a line `## Cut` (a heading of any level) or a line that starts with `**Cut**`, and the section's text after it: the concerns you found in the code, by the signals of a split: {} The section says either \"one slice\" with the reason, or the split: which slice this task builds (its declared assertions), for each other slice that leaves a proposed Issue text (followup kind, `Follow-up of #N`), and the map of each item of #N's definition of done to the slice that carries it.",
        super::review::SPLIT_SIGNALS
    )
}

/// The form of a design that adds a place that writes a pending entry, or lists a file of one
/// (`entry_words_missing`).
fn pending() -> String {
    let [en, ja] = SCREEN_WORDS;
    format!(
        "Pending writers, in a repository with `{ENTRY_WORDS_TEST}`: a design that adds a place that writes a pending entry, or a new case of one, names in `Files:` that test, `{en}` and `{ja}`, with the test's row and samples and the screen words in both languages; a design whose `Files:` name a file that test lists and that adds no such place says `{NO_PENDING_WRITER}` on a line of its own."
    )
}

/// The whole form, for a worker that has not written its note yet.
pub(crate) fn whole() -> String {
    format!(
        "a design note holds these parts:\n- {FILES}\n- {}\n- {}",
        cut(),
        pending()
    )
}

/// Whether `line`, the first after an opener of the section Cut that is not blank, is text of that
/// section: it holds a letter or a digit, and is no heading, no second opener and none of the
/// note's own labels. A line that starts with `#` is a heading, but for the number of an Issue
/// (`#12`).
fn is_cut_text(line: &str) -> bool {
    let heading = line
        .strip_prefix('#')
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()));
    line.chars().any(char::is_alphanumeric)
        && !heading
        && !line.starts_with("**Cut**")
        && !["Files:", "Fixes:", NO_PENDING_WRITER].contains(&line)
        && !line.starts_with("Lessons:")
}

/// Whether `note` has a section Cut with text: a line that is a heading `Cut`, or one that starts
/// with `**Cut**`, with a letter or a digit on the rest of that line, or with text
/// (`is_cut_text`) on the next line that is not blank.
fn has_cut(note: &str) -> bool {
    let lines: Vec<&str> = note.lines().map(str::trim_end).collect();
    (0..lines.len()).any(|i| {
        let level = lines[i].bytes().take_while(|b| *b == b'#').count();
        let own = if (1..=6).contains(&level) && lines[i][level..].trim_start() == "Cut" {
            ""
        } else if let Some(rest) = lines[i].strip_prefix("**Cut**") {
            rest
        } else {
            return false;
        };
        own.chars().any(char::is_alphanumeric)
            || lines[i + 1..]
                .iter()
                .find(|l| !l.is_empty())
                .is_some_and(|l| is_cut_text(l.trim_start()))
    })
}

/// What `note`, a design read at `base` of the project's clone `repo`, lacks of the form: the
/// refusal's words, with each missing part's form, or `None` when it has every part.
pub(crate) fn missing(note: &str, repo: &Path, base: &str) -> Option<String> {
    let mut parts = Vec::new();
    if files_of(note).is_none() {
        parts.push(FILES.to_string());
    }
    if !has_cut(note) {
        parts.push(cut());
    }
    if let Some((place, lacks)) = entry_words_missing(note, repo, base) {
        parts.push(format!(
            "{} Your `Files:` name {place}, which that test lists, and lack {}.",
            pending(),
            lacks.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "the design note lacks a part of its form; no round was spent. Add to the note, in this form:\n- {}",
            parts.join("\n- ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::has_cut;

    /// Diff review round 1: a section may start with the number of an Issue.
    #[test]
    fn a_cut_that_starts_with_an_issue_number_is_text_and_a_heading_is_not() {
        for opener in ["## Cut\n", "## Cut\n\n", "**Cut**\n"] {
            let has = |line: &str| has_cut(&format!("{opener}{line}\n"));
            assert!(has("#2875 is one slice: it changes one owner."), "{opener}");
            for heading in ["# 2 Limits", "## Limits", "##Cut", "#Limits", "## 2875"] {
                assert!(!has(heading), "{opener}{heading}");
            }
        }
    }
}

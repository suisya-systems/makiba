//! Issue 2747: whether a Python file shows that packages come from PyPI, each kind read in a strict
//! form. A reader says only yes or no and why it asks: no host is ever taken from a file's text.
//! A line or value outside the form is a question, never a yes of its own.

use serde_json::Value;

/// PyPI's index, byte for byte as the generators write it.
const INDEX: &str = "https://pypi.org/simple";

/// What a file says.
#[derive(Default)]
pub(super) struct Shown {
    /// It shows that packages come from PyPI.
    pub pypi: bool,
    /// Why the person is asked about it.
    pub questions: Vec<String>,
}

impl Shown {
    fn ask(&mut self, why: String) {
        if !self.questions.contains(&why) {
            self.questions.push(why);
        }
    }
}

/// A file that proposes nothing, and why.
fn refused(why: String) -> Shown {
    Shown {
        pypi: false,
        questions: vec![why],
    }
}

/// The name of a `[name]` or `[[name]]` line; None for any other line that starts with `[`.
fn header(line: &str) -> Option<&str> {
    let line = line.trim();
    let name = match line.strip_prefix("[[") {
        Some(rest) => rest.strip_suffix("]]")?,
        None => line.strip_prefix('[')?.strip_suffix(']')?,
    };
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    plain.then_some(name)
}

/// Whether a TOML line sets the key `source`, or a key below it, in whatever spelling.
fn sets_source(line: &str) -> bool {
    line.split_once('=').is_some_and(|(key, _)| {
        let first = key.split('.').next().unwrap_or(key).trim();
        first.trim_matches(['"', '\'']) == "source" || first.contains('\\')
    })
}

/// The value of `{ <key> = "<value>" }`.
fn inline<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.strip_prefix("{ ")?
        .strip_prefix(key)?
        .strip_prefix(" = \"")?
        .strip_suffix("\" }")
        .filter(|v| !v.contains('"'))
}

/// `uv.lock`: `version = 1`, and in each `[[package]]` one `source = ` line.
pub(super) fn uv_lock(text: &str) -> Shown {
    let mut shown = Shown::default();
    let mut versioned = false;
    let mut headed = false;
    // The `source` lines of the package being read, None outside one.
    let mut package: Option<usize> = None;
    // The table being read is that package's own, not one below it.
    let mut own = false;
    let unsourced = |n: Option<usize>| n.is_some_and(|n| n != 1);
    for line in text.lines() {
        if line.trim_start().starts_with('[') {
            let Some(name) = header(line) else {
                return refused(format!("makiba does not read the line {line:?}"));
            };
            headed = true;
            own = line.trim() == "[[package]]";
            if own {
                if unsourced(package) {
                    break;
                }
                package = Some(0);
            } else if !name.starts_with("package.") {
                if unsourced(package) {
                    break;
                }
                package = None;
            }
            continue;
        }
        if !headed && line == "version = 1" {
            versioned = true;
        }
        if !sets_source(line) {
            continue;
        }
        let Some(n) = package.as_mut() else {
            return refused("it names a source outside a package".into());
        };
        // A key of a table below the package (an extra named `source`) is not its source.
        if !own {
            continue;
        }
        let Some(source) = line.strip_prefix("source = ") else {
            return refused(format!("makiba does not read the line {line:?}"));
        };
        *n += 1;
        if inline(source, "registry") == Some(INDEX) {
            shown.pypi = true;
        } else if ["editable", "virtual", "directory", "path"]
            .iter()
            .any(|k| inline(source, k).is_some())
        {
        } else if ["git", "url"].iter().any(|k| inline(source, k).is_some()) {
            shown.ask(format!("a package comes from {source}"));
        } else {
            return refused(format!("{source} is a source makiba does not read"));
        }
    }
    if unsourced(package) {
        return refused("a package has no single source line".into());
    }
    if !versioned {
        return refused("makiba reads only version 1 of this lockfile".into());
    }
    shown
}

/// `poetry.lock` of lock-version 2.0 or 2.1: a package without `[package.source]` is PyPI's.
pub(super) fn poetry_lock(text: &str) -> Shown {
    #[derive(PartialEq)]
    enum At {
        Other,
        Metadata,
        Package,
        Source,
    }
    let mut shown = Shown::default();
    let mut at = At::Other;
    let mut versioned = false;
    // The open package has a `[package.source]`; None outside a package.
    let mut package: Option<bool> = None;
    // The open `[package.source]` has named its type.
    let mut typed = true;
    for line in text.lines() {
        if line.trim_start().starts_with('[') {
            let Some(name) = header(line) else {
                return refused(format!("makiba does not read the line {line:?}"));
            };
            if !typed {
                return refused("a package source names no type".into());
            }
            let line = line.trim();
            if line == "[package.source]" {
                if package != Some(false) {
                    return refused("a package source stands alone or twice".into());
                }
                package = Some(true);
                typed = false;
                at = At::Source;
                continue;
            }
            if name.contains("source") {
                return refused(format!("makiba does not read the table {line}"));
            }
            if name.starts_with("package.") {
                at = At::Other;
                continue;
            }
            shown.pypi |= package == Some(false);
            package = (line == "[[package]]").then_some(false);
            at = match line {
                "[[package]]" => At::Package,
                "[metadata]" => At::Metadata,
                _ => At::Other,
            };
            continue;
        }
        if sets_source(line) {
            return refused("it names a source in a form makiba does not read".into());
        }
        if at == At::Metadata
            && ["lock-version = \"2.0\"", "lock-version = \"2.1\""].contains(&line)
        {
            versioned = true;
        }
        if at == At::Source && line.starts_with("type = ") {
            if typed {
                return refused("a package source names two types".into());
            }
            typed = true;
            match line {
                "type = \"directory\"" | "type = \"file\"" => {}
                "type = \"git\"" | "type = \"url\"" => {
                    shown.ask("a package comes from a git or URL source".into())
                }
                _ => {
                    return refused(format!(
                        "a package comes from a source of {line}, which may be another index"
                    ));
                }
            }
        }
    }
    if !typed {
        return refused("a package source names no type".into());
    }
    shown.pypi |= package == Some(false);
    if !versioned {
        return refused("makiba reads only lock-version 2.0 or 2.1".into());
    }
    shown
}

/// `Pipfile.lock` of pipfile-spec 6, every source of it PyPI's index.
pub(super) fn pipfile_lock(text: &str) -> Shown {
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return refused(format!("not JSON makiba can read ({e})")),
    };
    if v["_meta"]["pipfile-spec"].as_i64() != Some(6) {
        return refused("makiba reads only pipfile-spec 6".into());
    }
    let Some(sources) = v["_meta"]["sources"].as_array().filter(|s| !s.is_empty()) else {
        return refused("it lists no source".into());
    };
    let mut names = Vec::new();
    for s in sources {
        match s["url"].as_str() {
            Some(INDEX) => names.extend(s["name"].as_str()),
            _ => return refused(format!("its source {} is not PyPI's index", s["url"])),
        }
    }
    let mut shown = Shown::default();
    for section in ["default", "develop"] {
        let Some(packages) = v[section].as_object() else {
            return refused(format!("it has no {section} object"));
        };
        for (name, p) in packages {
            let unread = || {
                refused(format!(
                    "the entry {name:?} is in a form makiba does not read"
                ))
            };
            let Some(entry) = p.as_object() else {
                return unread();
            };
            let from: Vec<&str> = ["git", "file", "path"]
                .into_iter()
                .filter(|k| entry.contains_key(*k))
                .collect();
            match from[..] {
                [] => {
                    let pinned = p["version"]
                        .as_str()
                        .and_then(|v| v.strip_prefix("=="))
                        .is_some_and(|v| !v.is_empty());
                    let indexed = entry
                        .get("index")
                        .is_none_or(|i| i.as_str().is_some_and(|i| names.contains(&i)));
                    if !pinned
                        || !indexed
                        || entry.contains_key("ref")
                        || entry.contains_key("editable")
                    {
                        return unread();
                    }
                    shown.pypi = true;
                }
                [key] if p[key].is_string() => {
                    if key != "path" {
                        shown.ask(format!("the package {name:?} comes from {}", p[key]));
                    }
                }
                _ => return unread(),
            }
        }
    }
    shown
}

/// A requirements file: comments, PyPI's index line, and requirements by name alone.
pub(super) fn requirements(text: &str) -> Shown {
    const NAME: &str = "[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?";
    const VERSION: &str = r"(?:===|==|!=|~=|>=|<=|>|<) *[A-Za-z0-9.*+!_-]+";
    // What pip takes for an archive file (`pip/_internal/utils/filetypes.py`).
    const ARCHIVES: [&str; 12] = [
        ".zip",
        ".whl",
        ".tar.bz2",
        ".tbz",
        ".tar.xz",
        ".txz",
        ".tlz",
        ".tar.lz",
        ".tar.lzma",
        ".tar.gz",
        ".tgz",
        ".tar",
    ];
    let form = format!(
        r"^(?P<name>{NAME})(?:\[{NAME}(?: *, *{NAME})*\])?(?: *{VERSION}(?: *, *{VERSION})*)?(?P<marker> *;[^#]*?)?(?:\s+--hash=sha256:[0-9a-f]{{64}})*(?:\s+#.*)?$"
    );
    let Ok(form) = regex::Regex::new(&form) else {
        return refused("makiba cannot read it".into());
    };
    // A line ending `\` goes on in the next, except a comment.
    let mut lines = Vec::new();
    let mut open = String::new();
    for line in text.lines() {
        match line.strip_suffix('\\') {
            Some(part) if !line.trim_start().starts_with('#') => open.push_str(part),
            _ => {
                open.push_str(line);
                lines.push(std::mem::take(&mut open));
            }
        }
    }
    lines.push(open);
    let mut shown = Shown::default();
    for line in &lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == format!("--index-url {INDEX}") || line == format!("-i {INDEX}") {
            continue;
        }
        let requirement = form.captures(line).is_some_and(|c| {
            let name = c["name"].to_ascii_lowercase();
            let marker = c.name("marker").map_or("", |m| m.as_str());
            !ARCHIVES.iter().any(|a| name.ends_with(a))
                && !marker.contains("--")
                && !marker.contains("${")
        });
        if !requirement {
            return refused(format!("makiba does not read the line {line:?}"));
        }
        shown.pypi = true;
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_written_in_another_spelling_is_never_passed_over() {
        for source in [
            r#"source={type="legacy",url="https://example.com/simple"}"#,
            r#"  source = { type = "legacy" }"#,
            r#""source" = { type = "legacy" }"#,
            r#"source.type = "legacy""#,
        ] {
            let lock = format!(
                "[[package]]\nname = \"a\"\n{source}\n[metadata]\nlock-version = \"2.1\"\n"
            );
            let read = poetry_lock(&lock);
            assert!(!read.pypi && !read.questions.is_empty(), "{source}");
            let lock = format!(
                "version = 1\n[[package]]\nsource = {{ registry = \"{INDEX}\" }}\n{source}\n"
            );
            let read = uv_lock(&lock);
            assert!(!read.pypi && !read.questions.is_empty(), "{source}");
        }
    }

    /// Every archive ending pip installs from a file (`pip/_internal/utils/filetypes.py`).
    #[test]
    fn an_archive_name_is_not_a_package_name() {
        for ending in [
            "zip", "whl", "tar.bz2", "tbz", "tar.xz", "txz", "tlz", "tar.lz", "tar.lzma", "tar.gz",
            "tgz", "tar",
        ] {
            for line in [
                format!("a-1.0.{ending}"),
                format!("A-1.0.{}", ending.to_uppercase()),
            ] {
                let read = requirements(&line);
                assert!(!read.pypi && !read.questions.is_empty(), "{line}");
            }
        }
    }

    #[test]
    fn only_the_packages_own_table_gives_its_uv_source() {
        let registry = format!("source = {{ registry = \"{INDEX}\" }}");
        let lock =
            format!("version = 1\n[[package]]\nname = \"a\"\n[package.metadata]\n{registry}\n");
        let read = uv_lock(&lock);
        assert!(!read.pypi && !read.questions.is_empty());
        // An extra named `source` is not the package's source.
        let lock = format!(
            "version = 1\n[[package]]\n{registry}\n[package.optional-dependencies]\nsource = []\n"
        );
        let read = uv_lock(&lock);
        assert!(read.pypi && read.questions.is_empty());
    }
}

//! The one owner of quoting a value in a command the person copies (Issue 1935). It names no
//! other module, so any module may use it.

/// `s` as one word of a POSIX shell: in single quotes, a `'` written as `'\''`.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `s` as one word: as it is when it holds only characters no shell reads specially, else
/// [`quote`]d, so the usual line stays as plain as it was.
pub fn word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./-+:,@".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_string()
    } else {
        quote(s)
    }
}

//! The line that adds the base's place to herdr-app (Issue 196), alone in its module so that the
//! person's `makiba setup` reaches it without the rest of the base (Issue 1868).

/// What the person runs on herdr-app's machine so that the app dials the base's place `session`
/// (`makiba up`, Issue 196). Measured with herdr-app on Windows and the base in WSL.
pub fn app_register_command(session: &str) -> String {
    format!("hc.exe machine add wsl --name {session} --session {session}")
}

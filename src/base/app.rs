//! The line that adds the base's place to herdr-app (Issue 196), alone in its module so that the
//! person's `makiba setup` reaches it without the rest of the base (Issue 1868).

/// What the person runs on herdr-app's machine so that the app dials the base's place `session`
/// (`makiba up`, Issue 196). Measured with herdr-app on Windows and the base in WSL.
pub fn app_register_command(session: &str) -> String {
    let session = crate::shell::word(session);
    format!("hc.exe machine add wsl --name {session} --session {session}")
}

/// Whether this shell is a WSL one, the only place the line above is printed (Issue 1913): WSL
/// sets `WSL_DISTRO_NAME` and `WSL_INTEROP` in it. The kernel's name is not read, as a container
/// on a WSL2 kernel has it too.
pub fn on_wsl() -> bool {
    ["WSL_DISTRO_NAME", "WSL_INTEROP"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()))
}

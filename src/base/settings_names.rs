//! The real base's names as the roles' settings write them: the `permissions.deny` rules on its
//! commands and folders, and its folders in the sandbox's `~/` form (spec section 6.2). The
//! registry of lines and steps (`src/lines.rs`) names these holders and silent deny rules through
//! this module, since no code outside `src/base/` names the base (`tests/base_seam.rs`).

/// The deny rule on the base's client command.
pub const DENY_CLIENT: &str = "Bash(hc:*)";
/// The deny rule on the base's server command.
pub const DENY_CORE: &str = "Bash(herdr-core:*)";
/// The deny rule on the base's window command.
pub const DENY_APP: &str = "Bash(herdr-app:*)";

/// The base server's configuration folder.
pub const CORE_CONFIG: &str = "~/.config/herdr-core";
/// The base server's state folder.
pub const CORE_STATE: &str = "~/.local/state/herdr-core";

/// The read and edit rules on the base server's configuration folder.
pub const READ_CORE_CONFIG: &str = "Read(~/.config/herdr-core/**)";
pub const EDIT_CORE_CONFIG: &str = "Edit(~/.config/herdr-core/**)";
/// The read and edit rules on the base window's configuration folder.
pub const READ_APP_CONFIG: &str = "Read(~/.config/herdr-app/**)";
pub const EDIT_APP_CONFIG: &str = "Edit(~/.config/herdr-app/**)";
/// The read and edit rules on the base server's state folder.
pub const READ_CORE_STATE: &str = "Read(~/.local/state/herdr-core/**)";
pub const EDIT_CORE_STATE: &str = "Edit(~/.local/state/herdr-core/**)";

//! Environment markers for the halves a session can be nested inside.
//!
//! A half sets the marker for the command it spawns, so a second one launched from inside that
//! command can tell it is nested and refuse before it takes the terminal.

/// Set by `gui!` for the program it starts.
pub const INSIDE_GUI: &str = "TUIGUI_INSIDE_GUI";

/// Whether `name` is present in this process's environment.
pub fn is_set(name: &str) -> bool {
    std::env::var_os(name).is_some()
}

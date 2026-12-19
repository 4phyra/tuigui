//! A `gui!` started by another `gui!` is refused before it touches the terminal.

#![cfg(target_os = "linux")]

use std::process::Command;

const INSIDE_GUI: &str = "TUIGUI_INSIDE_GUI";

fn run(env: Option<&str>) -> std::process::Output {
    let runtime = std::env::temp_dir().join("tuigui-gui-nesting");
    let _ = std::fs::remove_dir_all(&runtime);
    std::fs::create_dir_all(&runtime).expect("a runtime dir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_gui"));
    cmd.env_remove(INSIDE_GUI)
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["--channel", "unix", "--dbg-no-accept", "true"]);
    if let Some(env) = env {
        cmd.env(env, "1");
    }
    cmd.output().expect("gui runs")
}

fn text(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn gui_inside_gui_is_refused() {
    let output = run(Some(INSIDE_GUI));
    let text = text(&output);
    assert!(
        !output.status.success(),
        "gui inside gui exits with a failure: {text}"
    );
    assert!(
        text.contains("gui! cannot be started inside another gui!"),
        "the error explains what is wrong: {text}"
    );
}

#[test]
fn gui_outside_gui_is_not_a_nesting_error() {
    let output = run(None);
    let text = text(&output);
    assert!(
        !text.contains("cannot be started inside"),
        "only an enclosing gui! is a nesting error: {text}"
    );
}

//! The agent channel's pure facts: a socket's name and how a pixel pair is written.

use super::*;

#[test]
fn socket_name_names_uid_and_pid() {
    let name = socket_name(1000, 4242);
    assert_eq!(name, "tuigui-1000-4242");
    assert!(name.contains("1000"));
    assert!(name.contains("4242"));
}

#[test]
fn click_names_a_button_and_may_name_a_place() {
    use clap::Parser as _;

    let named = AgentCli::parse_from(["gui-agent", "--proc", "7", "click", "right", "10:20"]);
    assert!(matches!(
        named.action,
        Action::Click {
            button: Button::Right,
            at: Some(Position { x: 10, y: 20 })
        }
    ));

    let bare = AgentCli::parse_from(["gui-agent", "--proc", "7", "click", "middle"]);
    assert!(matches!(
        bare.action,
        Action::Click {
            button: Button::Middle,
            at: None
        }
    ));
}

#[test]
fn exit_is_an_agent_action() {
    use clap::Parser as _;

    let call = AgentCli::parse_from(["gui-agent", "--proc", "7", "exit"]);
    assert!(matches!(call.action, Action::Exit));
}

#[test]
fn a_place_past_one_hundred_percent_is_refused_by_the_usage_message() {
    use clap::Parser as _;

    let error = AgentCli::try_parse_from(["gui-agent", "--proc", "7", "click", "left", "150:0"])
        .expect_err("a place is a percentage");
    assert!(
        error.to_string().contains("not in 0..=100"),
        "the range is named: {error}"
    );
}

#[test]
fn a_word_that_is_not_x_y_is_refused_by_the_usage_message() {
    use clap::Parser as _;

    let error = AgentCli::try_parse_from(["gui-agent", "--proc", "7", "click", "left", "middle"])
        .expect_err("a place is X:Y");
    assert!(
        error.to_string().contains("expected X:Y"),
        "the shape is named: {error}"
    );
}

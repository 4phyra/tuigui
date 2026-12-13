//! `skill.md` is an Agent Skill, not a README: it is validated by the format's own parser.
use agent_skills::Skill;

#[test]
fn skill_md_is_a_valid_agent_skill() {
    let skill = Skill::parse(include_str!("../src/agent/skill.md"))
        .expect("skill.md is a valid Agent Skill");
    assert_eq!(skill.name().as_str(), "tuigui-gui-agent");
    assert!(!skill.body_trimmed().is_empty());
}

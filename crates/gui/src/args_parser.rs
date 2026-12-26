//! The grammar of a `gui` command line, as clap sees it.
//!
//! Three shapes, chosen by flags: `gui foot` draws a program, `gui --agent …` drives another
//! pane, `gui --skill` prints what an agent reads.
//!
//! These impls are written out rather than derived. A derived enum is a set of *commands*, and a
//! command is chosen by its own word in the line — which would take the program's first word
//! (`gui run foot`), and there is no reason for a user to say `run`. Flags do not choose enum
//! variants in clap's derive (see clap-rs/clap#2621), so the choice is read from the matches here.

use clap::{Arg, ArgAction, ArgMatches, Args as _, Parser as _};

use crate::{agent, Gui, Program};

impl Gui {
    /// The command line this process was started with.
    pub fn parse() -> Self {
        Self::parse_from(std::env::args_os())
    }

    /// The command line in `args`, read by whichever parser it is for.
    ///
    /// `gui --agent …` is the channel's own command line, and its words — its own `--help`
    /// included — belong to its own parser. clap answers `--help` before any flag is looked at,
    /// so the choice is made here rather than in the matches.
    pub fn parse_from<I, T>(args: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        if args.get(1).is_some_and(|arg| arg == "--agent") {
            // The name the agent's own usage message should carry: it is calling `gui-agent`, not
            // this binary's path with a flag in front of it.
            let words = std::iter::once("gui-agent".into()).chain(args.into_iter().skip(2));
            return Gui::Agent(agent::AgentCli::parse_from(words));
        }
        <Self as clap::Parser>::parse_from(args)
    }
}

impl clap::CommandFactory for Gui {
    fn command() -> clap::Command {
        // The session's own arguments are the plain form's, so they are declared by `Program` and
        // gathered into one group: both flags conflict with it, which is what keeps `--scale` or a
        // program out of an agent call. Gathered rather than listed, so a flag added to `Program`
        // is one this cannot forget to name.
        let mut command = Program::augment_args(
            clap::Command::new("gui")
                .about("Draw a program's output into the pane `tui` is serving")
                .arg(
                    Arg::new("agent")
                        .long("agent")
                        .action(ArgAction::SetTrue)
                        .conflicts_with("skill"),
                )
                .arg(Arg::new("skill").long("skill").action(ArgAction::SetTrue)),
        );
        let session: Vec<clap::Id> = command
            .get_arguments()
            .map(|arg| arg.get_id().clone())
            .filter(|id| *id != "agent" && *id != "skill" && *id != "command")
            .collect();
        command = command.group(clap::ArgGroup::new("session").multiple(true).args(session));
        ["agent", "skill"]
            .into_iter()
            .fold(command, |command, flag| {
                command.mut_arg(flag, |arg| arg.conflicts_with("session"))
            })
    }

    fn command_for_update() -> clap::Command {
        Self::command()
    }
}

impl clap::FromArgMatches for Gui {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let program = Program::from_arg_matches(matches)?;
        // A verb's words are the channel's own command line, parsed by its own parser: a usage
        // message should name `gui-agent`, the thing the agent is really calling.
        if matches.get_flag("agent") {
            return Ok(Gui::Agent(agent::AgentCli::parse_from(
                std::iter::once("gui-agent".to_string()).chain(program.command.iter().cloned()),
            )));
        }
        if matches.get_flag("skill") {
            return Ok(Gui::Skill);
        }
        Ok(Gui::Run(program))
    }

    fn update_from_arg_matches(&mut self, _matches: &ArgMatches) -> Result<(), clap::Error> {
        Ok(())
    }
}

impl clap::Parser for Gui {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fullscreen_is_optional() {
        let Gui::Run(program) = Gui::parse_from(["gui", "true"]) else {
            panic!("expected a program");
        };
        assert!(!program.no_fullscreen);

        let Gui::Run(program) = Gui::parse_from(["gui", "--no-fullscreen", "true"]) else {
            panic!("expected a program");
        };
        assert!(program.no_fullscreen);
    }
}

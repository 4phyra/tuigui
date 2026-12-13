//! The agent side of the channel: what an agent calls, and what it prints.
//!
//! One dial, one verb, one answer. Every verb is the pane's own — it is the running client that
//! captures and types — so this half only names a socket, waits for the answer, and puts the
//! result where the command line said.

use std::time::Duration;

use interprocess::local_socket::tokio::Stream;
use interprocess::local_socket::traits::tokio::Stream as _;
use interprocess::local_socket::{GenericNamespaced, ToNsName as _};
use tarpc::client::Config;
use tarpc::context::Context;
use tarpc::serde_transport;
use tokio_serde::formats::Bincode;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use tokio_util::time::FutureExt as _;

use super::{socket_name, Action, AgentClient};

/// The skill an agent reads to learn this channel: the verbs, the shapes, and the protocol.
pub const SKILL: &str = include_str!("skill.md");

/// What the agent call was asked to do: the pane, and one verb.
///
/// A parser of its own, not a subcommand: the words after `--agent` are this command line, and
/// a usage message should name `gui-agent` — the thing the agent is calling — rather than
/// `gui --agent`.
#[derive(Debug, clap::Parser)]
#[command(name = "gui-agent", about = "Drive a running gui pane from an agent")]
pub struct AgentCli {
    /// The pid of the gui client whose socket to dial.
    #[arg(long)]
    pub proc: u32,
    /// What to do to the pane.
    #[command(subcommand)]
    pub action: Action,
}

/// Dial the pane, do one thing to it, and print the file it wrote if it wrote one.
///
/// Server errors are the pane's, carried out as [`crate::Error`] so the process exits 1 with the
/// message on stderr.
pub async fn run(call: AgentCli) -> Result<(), crate::Error> {
    let AgentCli { proc, action } = call;
    let client = connect(proc).await?;

    if let Some(written) = client.call(Context::current(), action).await?? {
        println!("{written}");
    }
    Ok(())
}

/// Dial the pane whose client is `proc`: the socket is named after it.
async fn connect(proc: u32) -> Result<AgentClient, crate::Error> {
    let name =
        socket_name(rustix::process::geteuid().as_raw(), proc).to_ns_name::<GenericNamespaced>()?;

    let stream = Stream::connect(name)
        .timeout(Duration::from_secs(5))
        .await??;

    Ok(AgentClient::new(
        Config::default(),
        serde_transport::new(
            Framed::new(stream, LengthDelimitedCodec::new()),
            Bincode::default(),
        ),
    )
    .spawn())
}

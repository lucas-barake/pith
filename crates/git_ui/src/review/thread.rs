use anyhow::{Context as _, Result, bail};
use futures::AsyncWriteExt as _;
use serde::{Deserialize, Serialize};
use util::command::{Stdio, new_command};

/// The T3 Code thread of the agent that asked for the review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadLink {
    id: String,
    title: Option<String>,
    /// The `t3` command, which talks to the T3 Code that runs the thread.
    cli: String,
}

#[derive(Deserialize)]
struct ShownThread {
    thread: ThreadDetails,
}

#[derive(Deserialize)]
struct ThreadDetails {
    title: String,
}

impl ThreadLink {
    /// Finds the thread, so that a wrong id fails now and not when the user
    /// sends their comments.
    pub async fn find(id: String, cli: String) -> Result<Self> {
        let mut link = Self {
            id,
            title: None,
            cli,
        };
        let id = link.id.clone();
        let output = link
            .run(&["thread", "show", &id, "--messages", "1", "--json"], "")
            .await
            .with_context(|| format!("can't link the T3 thread {id}"))?;
        let shown: ShownThread =
            serde_json::from_str(&output).context("unexpected answer from the t3 command")?;
        link.title = Some(shown.thread.title);
        Ok(link)
    }

    pub fn name(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.id)
    }

    /// Sends a message to the thread. A busy agent gets it as its next turn.
    pub async fn send(&self, message: &str) -> Result<()> {
        self.run(&["thread", "send", &self.id, "-"], message)
            .await?;
        Ok(())
    }

    async fn run(&self, args: &[&str], input: &str) -> Result<String> {
        let mut child = new_command(&self.cli)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("can't run {}", self.cli))?;
        let mut stdin = child.stdin.take().context("no input for the t3 command")?;
        // The command may exit before it reads everything. Its own error says
        // more than the closed pipe, so that one is checked last.
        let written = stdin.write_all(input.as_bytes()).await;
        drop(stdin);
        let output = child.output().await?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            let error = match error.trim() {
                "" => String::from_utf8_lossy(&output.stdout).trim().to_string(),
                error => error.to_string(),
            };
            bail!("the t3 command failed: {error}");
        }
        written.context("the t3 command did not read the message")?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

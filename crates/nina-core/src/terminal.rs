//! Optional terminal sidebar facts from the current Nvim attachment.

use serde::{Deserialize, Serialize};

/// The latest verified facts about a terminal buffer, independent of its visibility in windows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalState {
    /// Terminal-reported title, when available. Not necessarily the name of the current command.
    pub title: Option<String>,
    /// Terminal-reported directory context, never an editor cwd request.
    pub directory: Option<String>,
    /// Latest reported shell command state. Does not imply the job is alive.
    pub command: Command,
    /// Latest explicit progress hint, cleared at command boundaries or job exit.
    pub progress: Option<Progress>,
    /// An explicit background notification has not been visited yet.
    pub unread: bool,
    /// Evidence about the terminal job, not any command it might be running.
    pub job: Job,
}

/// What is known about the terminal job (if any).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Job {
    /// Neither a live job nor an exit is confirmed, including terminals without a job.
    #[default]
    Unknown,
    /// Nvim reported a live job.
    Live,
    /// Nvim reported this job's exit status, including zero.
    Exited(i32),
}

/// Explicit boundaries for one command within a terminal job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    /// No reliable status was reported for a command.
    #[default]
    Unknown,
    /// A command started and no later boundary was reported.
    Running,
    /// A command finished, optionally with its own status (not the job's exit).
    Finished(Option<u8>),
}

/// Explicit progress state, unrelated to success or failure of commands and jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Progress {
    /// A bounded 0–100 percent, including 100% without a completion signal.
    Percent(u8),
    /// Work reported without a percentage.
    Indeterminate,
    /// Error state and an optional bounded percentage.
    Error(Option<u8>),
    /// Paused state and an optional bounded percentage.
    Paused(Option<u8>),
}

/// Ordered observations from the session's terminal metadata subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalUpdate {
    /// Verified terminal classification or a replacement of the terminal instance.
    Opened(Job),
    /// The buffer is no longer a terminal or has been removed.
    Removed,
    /// Latest reported title; `None` clears the previous title.
    Title(Option<String>),
    /// An existing job was confirmed live by a late-attachment read.
    Live,
    /// Verified job exit status. Buffer removal is not a job exit.
    Exited(i32),
    /// Latest reported directory, if any.
    Directory(Option<String>),
    /// A new prompt was reported, not a command result.
    Prompt,
    /// An explicit command started.
    CommandStarted,
    /// An explicit result stands alone; a bare boundary only finishes an observed command.
    CommandFinished(Option<u8>),
    /// Explicit progress update or reset.
    Progress(Option<Progress>),
    /// An explicit notification arrived for a background terminal.
    Attention,
    /// Nvim confirmed a visit to the terminal.
    Visited,
}

impl TerminalState {
    /// Applies an update to this terminal instance.
    pub(crate) fn apply(&mut self, update: TerminalUpdate) {
        match update {
            TerminalUpdate::Opened(job) => {
                *self = Self {
                    job,
                    ..Self::default()
                }
            }
            TerminalUpdate::Title(title) => self.title = title,
            TerminalUpdate::Directory(directory) => self.directory = directory,
            TerminalUpdate::Visited => self.unread = false,
            _ if matches!(self.job, Job::Exited(_)) => {}
            TerminalUpdate::Live => self.job = Job::Live,
            TerminalUpdate::Exited(status) => {
                self.job = Job::Exited(status);
                self.progress = None;
                self.command = Command::Unknown;
            }
            TerminalUpdate::Prompt => {
                self.progress = None;
                if self.command == Command::Running {
                    self.command = Command::Unknown;
                }
            }
            TerminalUpdate::CommandStarted => {
                self.command = Command::Running;
                self.progress = None;
            }
            TerminalUpdate::CommandFinished(status) => {
                if status.is_some() || self.command == Command::Running {
                    self.command = Command::Finished(status);
                }
                self.progress = None;
            }
            TerminalUpdate::Progress(progress) => self.progress = progress,
            TerminalUpdate::Attention => self.unread = true,
            TerminalUpdate::Removed => {}
        }
    }
}

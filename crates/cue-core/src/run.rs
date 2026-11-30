//! Run state machine (DESIGN §7.1).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Reserved for approval gates; unused in v1.
    Pending,
    Queued,
    Starting,
    Running,
    Succeeded,
    Failed,
    Stopped,
    Killed,
    TimedOut,
    /// Supervisor vanished without writing `exit.json`.
    Lost,
    /// Removed before it started.
    Cancelled,
    /// A schedule fired but permission/param checks failed; never ran.
    Skipped,
}

impl RunState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Failed
                | Self::Stopped
                | Self::Killed
                | Self::TimedOut
                | Self::Lost
                | Self::Cancelled
                | Self::Skipped
        )
    }

    /// Whether `self -> next` is a legal transition.
    pub fn can_transition_to(self, next: RunState) -> bool {
        use RunState::*;
        matches!(
            (self, next),
            (Pending, Queued | Cancelled)
                | (Queued, Starting | Cancelled)
                | (Starting, Running | Failed | Lost)
                | (
                    Running,
                    Succeeded | Failed | Stopped | Killed | TimedOut | Lost
                )
        )
    }
}

/// What caused a run (DESIGN §11.1, `CUE_TRIGGER`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Trigger {
    Manual,
    Schedule(String),
    ApiToken(String),
    RetryOf(crate::ids::RunId),
}

#[cfg(test)]
mod tests {
    use super::RunState::*;

    #[test]
    fn terminal_states_have_no_exits() {
        let all = [
            Pending, Queued, Starting, Running, Succeeded, Failed, Stopped, Killed, TimedOut, Lost,
            Cancelled, Skipped,
        ];
        for from in all.into_iter().filter(|s| s.is_terminal()) {
            for to in all {
                assert!(!from.can_transition_to(to), "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn happy_path() {
        assert!(Queued.can_transition_to(Starting));
        assert!(Starting.can_transition_to(Running));
        assert!(Running.can_transition_to(Succeeded));
        assert!(!Queued.can_transition_to(Succeeded));
    }
}

//! The questions of the status line: what each one asks, its prompt and the focus that it
//! answers in.

use super::{App, Focus};

/// The label of Esc after a question: nothing happens.
pub(crate) const CANCEL: &str = "cancel";
use crate::model::ConvId;

/// A pending confirmation on the status line. The very next key or click answers it. Only
/// `:delete`, `:block` and `:logout` ask, and `y` confirms.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Question {
    pub ask: Ask,
    /// The prompt as it was put on the status line, empty until `actions::ask` shows it.
    pub shown: String,
}

/// What a question is about.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Ask {
    /// This own message is deleted for everyone.
    DeleteMessage(String),
    /// This send leaves the outbox before the network gets it.
    DeleteUnsent(String),
    /// This conversation is reported, blocked and deleted.
    Block(ConvId),
    /// This conversation is deleted for us.
    DeleteConversation(ConvId),
    /// This account is logged out: revoked on the network, its data removed here. Asked in the
    /// list or in the chat, and answered there.
    Logout { account: String, asked_in: Focus },
}

impl Question {
    pub(crate) const fn new(ask: Ask) -> Self {
        Self {
            ask,
            shown: String::new(),
        }
    }

    /// The text that asks it. The answers follow it on the row (`answers`, `CANCEL`).
    pub(crate) fn prompt(&self, app: &App) -> String {
        let what = match &self.ask {
            Ask::DeleteMessage(_) => "delete for everyone".to_owned(),
            Ask::DeleteUnsent(_) => "delete the unsent message".to_owned(),
            Ask::DeleteConversation(conv) => {
                format!("delete {} for you", question_title(app, conv))
            }
            Ask::Block(conv) => format!(
                "report {} as spam, block and delete it",
                question_title(app, conv)
            ),
            Ask::Logout { account, .. } => {
                format!("log out of {account}: revoke this device and remove its chats here")
            }
        };
        format!("{what}?")
    }

    /// The one answer key and its label, drawn after the text by `frame::draw_question`.
    pub(crate) const fn answers(&self) -> [(char, &'static str); 1] {
        let label = match self.ask {
            Ask::DeleteMessage(_) | Ask::DeleteUnsent(_) | Ask::DeleteConversation(_) => "delete",
            Ask::Block(_) => "block",
            Ask::Logout { .. } => "log out",
        };
        [('y', label)]
    }

    /// The focus that `y` must be pressed in: the part that the question is about.
    pub(crate) const fn focus(&self) -> Focus {
        match self.ask {
            Ask::DeleteMessage(_) | Ask::DeleteUnsent(_) => Focus::Timeline,
            Ask::Block(_) | Ask::DeleteConversation(_) => Focus::Sidebar,
            Ask::Logout { asked_in, .. } => asked_in,
        }
    }

    /// The status line once anything else answered it.
    pub(crate) const fn cancelled(&self) -> &'static str {
        match self.ask {
            Ask::DeleteMessage(_) | Ask::DeleteUnsent(_) | Ask::DeleteConversation(_) => {
                "delete cancelled"
            }
            Ask::Block(_) => "block cancelled",
            Ask::Logout { .. } => "logout cancelled",
        }
    }
}

/// A chat's title for a question, its id when the list no longer has it.
fn question_title(app: &App, conv: &ConvId) -> String {
    app.convs
        .iter()
        .find(|c| &c.id == conv)
        .map_or_else(|| conv.to_string(), |c| c.title.clone())
}

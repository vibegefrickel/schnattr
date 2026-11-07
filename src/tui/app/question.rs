//! The questions of the status line: what each one asks, its prompt and the focus that it
//! answers in.

use super::{App, Focus};
use crate::model::ConvId;

/// A pending confirmation on the status line; the very next key or click answers it. Only
/// `:delete`, `:block` and `:logout` ask, and `y` confirms.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Question {
    pub ask: Ask,
    /// The prompt as it was put on the status line, empty until `actions::ask` shows it.
    pub shown: String,
}

/// What a question is about.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ask {
    /// This own message is deleted for everyone.
    DeleteMessage(String),
    /// This conversation is reported, blocked and deleted.
    Block(ConvId),
    /// This conversation is deleted for us.
    DeleteConversation(ConvId),
    /// This account is logged out: revoked on the network, its data removed here. Asked in the
    /// list or in the chat, and answered there.
    Logout { account: String, asked_in: Focus },
}

impl Question {
    pub fn new(ask: Ask) -> Self {
        Self {
            ask,
            shown: String::new(),
        }
    }

    /// The status line that asks it.
    pub fn prompt(&self, app: &App) -> String {
        let what = match &self.ask {
            Ask::DeleteMessage(_) => "delete for everyone".to_owned(),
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
        format!("{what}? y/n")
    }

    /// The focus that `y` must be pressed in: the part that the question is about.
    pub fn focus(&self) -> Focus {
        match self.ask {
            Ask::DeleteMessage(_) => Focus::Timeline,
            Ask::Block(_) | Ask::DeleteConversation(_) => Focus::Sidebar,
            Ask::Logout { asked_in, .. } => asked_in,
        }
    }

    /// The status line once anything else answered it.
    pub fn cancelled(&self) -> &'static str {
        match self.ask {
            Ask::DeleteMessage(_) | Ask::DeleteConversation(_) => "delete cancelled",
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

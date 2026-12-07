//! What the keys do: open chats, page history, send, vote, search, open attachments.
//! Anything that talks to the daemon goes through `app.tasks.request` and comes back as a `Msg`.

mod attachments;
mod commands;
mod gallery;
mod modes;
mod open;
mod record;
mod search;
mod send;
mod tabs;
mod vote;

pub(super) use attachments::{open_attachment, open_outside, save_attachments, yank};
pub(super) use commands::{complete_command, open_command, run_command};
pub(super) use gallery::show as show_gallery;
pub(super) use modes::{
    QUICK_REACTIONS, cancel_mode, confirm, drop_hidden_question, expire_status, mark_all_read,
    start_attach, start_edit, start_react, start_typed_attach, toggle_mute, toggle_pin,
};
pub(super) use open::{
    after_reload, close_open, flush_pending_open, follow_merge, load_newer, load_older, mark_read,
    mark_read_when_due, open_anywhere, open_chat, open_selected, reload, reload_accounts,
    reload_conversations, reopen, scroll_tall_message, step_down, step_up, to_newest,
};
pub(super) use record::{
    cancel_recording, recording_stopped, send_recording, start_recording, tick_recording,
};
pub(super) use search::{
    close_search, edit_search_query, jump_to_result, run_search, start_search,
};
pub(super) use send::{
    restore_edit, restore_unsent, retry_send, send_files, send_reaction, submit_composer,
};
pub(super) use tabs::{
    click_conversation, cycle_tab, open_next_unread, select_conv_anywhere, select_tab,
    toggle_layout, toggle_list,
};
pub(super) use vote::start_vote;

#[cfg(test)]
pub(super) use attachments::{
    Opening, download_name, first_link, free_name, launch, opening, video_player,
};
#[cfg(test)]
pub(super) use gallery::folder as gallery_folder;
#[cfg(test)]
pub(crate) use modes::STATUS_SHOWN_FOR;
#[cfg(test)]
pub(crate) use open::OPEN_DEBOUNCE;
#[cfg(test)]
pub(crate) use record::NO_FFMPEG;
#[cfg(test)]
pub(crate) use send::send_composer;

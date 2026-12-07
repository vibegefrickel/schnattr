//! Slack's mrkdwn and Block Kit text as plain text, and escaping of outgoing text.

use serde_json::Value;

use super::{
    emoji::{emoji_of, shortcodes},
    names::Directory,
};

/// Slack mrkdwn as plain text. The function resolves `<…>` tokens, decodes entities and turns
/// known shortcodes into emoji. `*bold*` and the other marks stay as typed.
pub(super) fn plain_text(names: &Directory, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('<') {
        out.push_str(&shortcodes(names, &decode(before)));
        let Some((token, tail)) = after.split_once('>') else {
            out.push('<');
            rest = after;
            continue;
        };
        out.push_str(&resolve(names, token));
        rest = tail;
    }
    out.push_str(&shortcodes(names, &decode(rest)));
    out
}

/// The three entities Slack escapes.
fn decode(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// One `<…>` token: a mention, channel link, special mention or link.
fn resolve(names: &Directory, token: &str) -> String {
    let (target, label) = match token.split_once('|') {
        Some((target, label)) if !label.is_empty() => (target, Some(decode(label))),
        Some((target, _)) => (target, None),
        None => (token, None),
    };
    if let Some(user) = target.strip_prefix('@') {
        return format!("@{}", label.unwrap_or_else(|| names.user_name(user)));
    }
    if let Some(channel) = target.strip_prefix('#') {
        let name = label
            .or_else(|| names.channel_name(channel))
            .unwrap_or_else(|| channel.to_owned());
        return format!("#{name}");
    }
    if let Some(special) = target.strip_prefix('!') {
        return special_mention(special, label);
    }
    let url = decode(target);
    match label {
        Some(label) if !same_link(&url, &label) => format!("{label} ({url})"),
        Some(label) => label,
        None => url,
    }
}

/// `<!here>`, `<!channel>`, `<!everyone>`, `<!subteam^S…|@team>`, `<!date^…|fallback>`.
fn special_mention(special: &str, label: Option<String>) -> String {
    let command = special.split('^').next().unwrap_or_default();
    match command {
        "here" | "channel" | "everyone" => format!("@{command}"),
        "subteam" => label.unwrap_or_else(|| "@group".to_owned()),
        _ => label.unwrap_or_else(|| format!("@{command}")),
    }
}

/// Whether a link's label repeats its URL (`<https://a.org|a.org>`, `<mailto:x|x>`).
fn same_link(url: &str, label: &str) -> bool {
    let bare = ["https://", "http://", "mailto:"]
        .into_iter()
        .find_map(|scheme| url.strip_prefix(scheme))
        .unwrap_or(url);
    bare.trim_end_matches('/') == label.trim_end_matches('/')
}

/// Text of Block Kit blocks, for messages that carry no `text` of their own.
pub(super) fn blocks_text(names: &Directory, blocks: &[Value]) -> String {
    let mut out = String::new();
    for block in blocks {
        block_text(names, block, &mut out);
    }
    out.trim().to_owned()
}

/// One block or element: leaves add their text, and containers add their children, line by line.
fn block_text(names: &Directory, v: &Value, out: &mut String) {
    if let Some(text) = element_text(names, v) {
        out.push_str(&text);
        return;
    }
    let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
    if let Some(text) = v.get("text").filter(|t| t.is_object()) {
        block_text(names, text, out);
    }
    for key in ["elements", "fields"] {
        for child in v.get(key).and_then(Value::as_array).into_iter().flatten() {
            if kind == "rich_text_list" {
                out.push_str("- ");
            }
            block_text(names, child, out);
        }
    }
    if matches!(
        kind,
        "section" | "header" | "rich_text_section" | "rich_text_preformatted" | "rich_text_quote"
    ) && !out.ends_with('\n')
    {
        out.push('\n');
    }
}

/// The text of a leaf element, `None` for containers.
fn element_text(names: &Directory, v: &Value) -> Option<String> {
    let field = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default();
    let text = match v.get("type").and_then(Value::as_str)? {
        "text" if v.get("text").is_some_and(Value::is_string) => field("text").to_owned(),
        "mrkdwn" | "plain_text" => plain_text(names, field("text")),
        "link" if field("text").is_empty() => field("url").to_owned(),
        "link" => {
            let url = field("url");
            let label = field("text");
            if same_link(url, label) {
                label.to_owned()
            } else {
                format!("{label} ({url})")
            }
        }
        "user" => format!("@{}", names.user_name(field("user_id"))),
        "channel" => {
            let id = field("channel_id");
            format!(
                "#{}",
                names.channel_name(id).unwrap_or_else(|| id.to_owned())
            )
        }
        "usergroup" => "@group".to_owned(),
        "broadcast" => format!("@{}", field("range")),
        "emoji" => emoji_of(names, field("name")),
        "image" => String::new(),
        _ => return None,
    };
    Some(text)
}

/// Text as the `text` fields of Slack take it. The function escapes the three control
/// characters of mrkdwn and leaves everything else (`*bold*`, `:emoji:`) for Slack to format.
pub(super) fn escape_outgoing(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

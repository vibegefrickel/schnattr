//! Slack emoji shortcodes <-> Unicode: standard names, skin tones, custom emoji aliases.

use super::names::Directory;

/// The emoji for a shortcode (`thumbsup`, `+1::skin-tone-3`). A custom emoji that aliases a
/// standard emoji resolves to it. Any other stays `:name:`, with its tone.
pub(super) fn emoji_of(names: &Directory, raw: &str) -> String {
    let (name, tone) = split_tone(raw);
    let unicode = standard(name).or_else(|| names.alias_of(name).and_then(|a| standard(&a)));
    match (unicode, tone) {
        (Some(emoji), Some(tone)) => with_skin_tone(emoji, tone),
        (Some(emoji), None) => emoji.to_owned(),
        (None, _) => format!(":{raw}:"),
    }
}

/// `name::skin-tone-N` -> (`name`, N) for the tones 2 to 6.
fn split_tone(raw: &str) -> (&str, Option<u32>) {
    match raw.split_once("::skin-tone-") {
        Some((name, tone)) => (name, tone.parse().ok().filter(|t| (2..=6).contains(t))),
        None => (raw, None),
    }
}

/// `emoji` with the Fitzpatrick modifier for Slack's skin tone 2 to 6 after its first character.
fn with_skin_tone(emoji: &str, tone: u32) -> String {
    let mut chars = emoji.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let rest = chars.as_str();
    let rest = rest.strip_prefix('\u{FE0F}').unwrap_or(rest);
    match char::from_u32(0x1F3FB + tone - 2) {
        Some(modifier) => format!("{first}{modifier}{rest}"),
        None => emoji.to_owned(),
    }
}

/// Known `:shortcode:`s in text as emoji, with an optional `::skin-tone-N:`. Anything else
/// (custom emoji, `12:30:00`) stays as typed.
pub(super) fn shortcodes(names: &Directory, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(':') {
        out.push_str(before);
        let found = after
            .split_once(':')
            .filter(|(name, _)| is_shortcode(name))
            .and_then(|(name, tail)| {
                let (tone, tail) = tone_suffix(tail);
                let emoji = standard(name).map(str::to_owned).or_else(|| {
                    names
                        .alias_of(name)
                        .and_then(|a| standard(&a))
                        .map(str::to_owned)
                })?;
                Some((
                    tone.map_or_else(|| emoji.clone(), |t| with_skin_tone(&emoji, t)),
                    tail,
                ))
            });
        if let Some((emoji, tail)) = found {
            out.push_str(&emoji);
            rest = tail;
        } else {
            out.push(':');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// A `:skin-tone-N:` right after a shortcode, and the text after it.
fn tone_suffix(tail: &str) -> (Option<u32>, &str) {
    tail.strip_prefix(":skin-tone-")
        .and_then(|t| t.split_once(':'))
        .and_then(|(n, rest)| Some((n.parse::<u32>().ok().filter(|n| (2..=6).contains(n))?, rest)))
        .map_or((None, tail), |(tone, rest)| (Some(tone), rest))
}

/// The characters Slack allows in an emoji name.
fn is_shortcode(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_+-'".contains(&b))
}

/// The Slack name for an emoji that we react with: `+1::skin-tone-4` for a toned one, the name
/// itself for a custom emoji shown as `:name:`. When no Slack name is known, the result is
/// `None`.
pub(super) fn shortcode_of(emoji: &str) -> Option<String> {
    let emoji = emoji.trim();
    if let Some(name) = emoji.strip_prefix(':').and_then(|e| e.strip_suffix(':')) {
        return is_shortcode(split_tone(name).0).then(|| name.to_owned());
    }
    let mut tone = None;
    let base: String = emoji
        .chars()
        .filter(|c| match u32::from(*c) {
            modifier @ 0x1F3FB..=0x1F3FF => {
                tone = Some(modifier - 0x1F3FB + 2);
                false
            }
            _ => true,
        })
        .collect();
    let bare = |s: &str| s.chars().filter(|c| *c != '\u{FE0F}').collect::<String>();
    let wanted = bare(&base);
    let (name, _) = EMOJI.iter().find(|(_, e)| bare(e) == wanted)?;
    Some(match tone {
        Some(tone) => format!("{name}::skin-tone-{tone}"),
        None => (*name).to_owned(),
    })
}

/// The Unicode emoji of a standard Slack shortcode.
fn standard(name: &str) -> Option<&'static str> {
    EMOJI
        .iter()
        .find(|(short, _)| *short == name)
        .map(|(_, emoji)| *emoji)
}

/// Slack's names (emoji-data short names) of the emoji people use most.
const EMOJI: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("thumbsup", "👍"),
    ("-1", "👎"),
    ("thumbsdown", "👎"),
    ("heart", "❤️"),
    ("orange_heart", "🧡"),
    ("yellow_heart", "💛"),
    ("green_heart", "💚"),
    ("blue_heart", "💙"),
    ("purple_heart", "💜"),
    ("black_heart", "🖤"),
    ("white_heart", "🤍"),
    ("broken_heart", "💔"),
    ("two_hearts", "💕"),
    ("sparkling_heart", "💖"),
    ("heart_eyes", "😍"),
    ("smile", "😄"),
    ("smiley", "😃"),
    ("grinning", "😀"),
    ("grin", "😁"),
    ("laughing", "😆"),
    ("satisfied", "😆"),
    ("joy", "😂"),
    ("rolling_on_the_floor_laughing", "🤣"),
    ("sweat_smile", "😅"),
    ("slightly_smiling_face", "🙂"),
    ("upside_down_face", "🙃"),
    ("wink", "😉"),
    ("blush", "😊"),
    ("innocent", "😇"),
    ("relaxed", "☺️"),
    ("relieved", "😌"),
    ("smirk", "😏"),
    ("kissing_heart", "😘"),
    ("yum", "😋"),
    ("stuck_out_tongue", "😛"),
    ("stuck_out_tongue_winking_eye", "😜"),
    ("zany_face", "🤪"),
    ("money_mouth_face", "🤑"),
    ("hugging_face", "🤗"),
    ("hugs", "🤗"),
    ("thinking_face", "🤔"),
    ("thinking", "🤔"),
    ("shushing_face", "🤫"),
    ("face_with_hand_over_mouth", "🤭"),
    ("face_with_monocle", "🧐"),
    ("nerd_face", "🤓"),
    ("sunglasses", "😎"),
    ("star-struck", "🤩"),
    ("partying_face", "🥳"),
    ("smiling_face_with_3_hearts", "🥰"),
    ("neutral_face", "😐"),
    ("expressionless", "😑"),
    ("no_mouth", "😶"),
    ("face_with_rolling_eyes", "🙄"),
    ("grimacing", "😬"),
    ("confused", "😕"),
    ("worried", "😟"),
    ("slightly_frowning_face", "🙁"),
    ("disappointed", "😞"),
    ("pensive", "😔"),
    ("cry", "😢"),
    ("sob", "😭"),
    ("scream", "😱"),
    ("fearful", "😨"),
    ("cold_sweat", "😰"),
    ("flushed", "😳"),
    ("pleading_face", "🥺"),
    ("rage", "😡"),
    ("angry", "😠"),
    ("triumph", "😤"),
    ("exploding_head", "🤯"),
    ("dizzy_face", "😵"),
    ("sleeping", "😴"),
    ("sleepy", "😪"),
    ("yawning_face", "🥱"),
    ("mask", "😷"),
    ("face_with_thermometer", "🤒"),
    ("nauseated_face", "🤢"),
    ("face_vomiting", "🤮"),
    ("sneezing_face", "🤧"),
    ("hot_face", "🥵"),
    ("cold_face", "🥶"),
    ("melting_face", "🫠"),
    ("saluting_face", "🫡"),
    ("smiling_face_with_tear", "🥲"),
    ("cowboy_hat_face", "🤠"),
    ("clown_face", "🤡"),
    ("skull", "💀"),
    ("ghost", "👻"),
    ("alien", "👽"),
    ("robot_face", "🤖"),
    ("hankey", "💩"),
    ("poop", "💩"),
    ("see_no_evil", "🙈"),
    ("hear_no_evil", "🙉"),
    ("speak_no_evil", "🙊"),
    ("wave", "👋"),
    ("raised_hand", "✋"),
    ("hand", "✋"),
    ("ok_hand", "👌"),
    ("v", "✌️"),
    ("crossed_fingers", "🤞"),
    ("hand_with_index_and_middle_fingers_crossed", "🤞"),
    ("the_horns", "🤘"),
    ("metal", "🤘"),
    ("call_me_hand", "🤙"),
    ("point_left", "👈"),
    ("point_right", "👉"),
    ("point_up", "☝️"),
    ("point_up_2", "👆"),
    ("point_down", "👇"),
    ("fist", "✊"),
    ("facepunch", "👊"),
    ("punch", "👊"),
    ("clap", "👏"),
    ("raised_hands", "🙌"),
    ("open_hands", "👐"),
    ("palms_up_together", "🤲"),
    ("handshake", "🤝"),
    ("pray", "🙏"),
    ("writing_hand", "✍️"),
    ("muscle", "💪"),
    ("heart_hands", "🫶"),
    ("eyes", "👀"),
    ("eye", "👁️"),
    ("brain", "🧠"),
    ("shrug", "🤷"),
    ("man-shrugging", "🤷‍♂️"),
    ("woman-shrugging", "🤷‍♀️"),
    ("face_palm", "🤦"),
    ("man-facepalming", "🤦‍♂️"),
    ("woman-facepalming", "🤦‍♀️"),
    ("fire", "🔥"),
    ("tada", "🎉"),
    ("confetti_ball", "🎊"),
    ("sparkles", "✨"),
    ("star", "⭐"),
    ("star2", "🌟"),
    ("zap", "⚡"),
    ("boom", "💥"),
    ("100", "💯"),
    ("rocket", "🚀"),
    ("trophy", "🏆"),
    ("medal", "🏅"),
    ("gift", "🎁"),
    ("balloon", "🎈"),
    ("birthday", "🎂"),
    ("cake", "🍰"),
    ("coffee", "☕"),
    ("tea", "🍵"),
    ("beer", "🍺"),
    ("beers", "🍻"),
    ("wine_glass", "🍷"),
    ("champagne", "🍾"),
    ("pizza", "🍕"),
    ("hamburger", "🍔"),
    ("doughnut", "🍩"),
    ("cookie", "🍪"),
    ("white_check_mark", "✅"),
    ("heavy_check_mark", "✔️"),
    ("ballot_box_with_check", "☑️"),
    ("x", "❌"),
    ("negative_squared_cross_mark", "❎"),
    ("heavy_plus_sign", "➕"),
    ("heavy_minus_sign", "➖"),
    ("warning", "⚠️"),
    ("no_entry", "⛔"),
    ("no_entry_sign", "🚫"),
    ("construction", "🚧"),
    ("rotating_light", "🚨"),
    ("question", "❓"),
    ("grey_question", "❔"),
    ("exclamation", "❗"),
    ("heavy_exclamation_mark", "❗"),
    ("bangbang", "‼️"),
    ("bulb", "💡"),
    ("memo", "📝"),
    ("pencil", "📝"),
    ("pencil2", "✏️"),
    ("pushpin", "📌"),
    ("round_pushpin", "📍"),
    ("paperclip", "📎"),
    ("link", "🔗"),
    ("lock", "🔒"),
    ("unlock", "🔓"),
    ("key", "🔑"),
    ("mag", "🔍"),
    ("bell", "🔔"),
    ("mega", "📣"),
    ("loudspeaker", "📢"),
    ("speech_balloon", "💬"),
    ("thought_balloon", "💭"),
    ("calendar", "📆"),
    ("date", "📅"),
    ("hourglass", "⌛"),
    ("hourglass_flowing_sand", "⏳"),
    ("alarm_clock", "⏰"),
    ("stopwatch", "⏱️"),
    ("email", "📧"),
    ("envelope", "✉️"),
    ("inbox_tray", "📥"),
    ("outbox_tray", "📤"),
    ("package", "📦"),
    ("computer", "💻"),
    ("iphone", "📱"),
    ("phone", "☎️"),
    ("camera", "📷"),
    ("movie_camera", "🎥"),
    ("headphones", "🎧"),
    ("musical_note", "🎵"),
    ("books", "📚"),
    ("book", "📖"),
    ("chart_with_upwards_trend", "📈"),
    ("chart_with_downwards_trend", "📉"),
    ("bar_chart", "📊"),
    ("moneybag", "💰"),
    ("money_with_wings", "💸"),
    ("wrench", "🔧"),
    ("hammer", "🔨"),
    ("hammer_and_wrench", "🛠️"),
    ("gear", "⚙️"),
    ("bug", "🐛"),
    ("zzz", "💤"),
    ("sweat_drops", "💦"),
    ("sweat", "😓"),
    ("dash", "💨"),
    ("ok", "🆗"),
    ("new", "🆕"),
    ("arrow_right", "➡️"),
    ("arrow_left", "⬅️"),
    ("arrow_up", "⬆️"),
    ("arrow_down", "⬇️"),
    ("arrows_counterclockwise", "🔄"),
    ("red_circle", "🔴"),
    ("large_green_circle", "🟢"),
    ("large_yellow_circle", "🟡"),
    ("large_blue_circle", "🔵"),
    ("white_circle", "⚪"),
    ("black_circle", "⚫"),
    ("checkered_flag", "🏁"),
    ("triangular_flag_on_post", "🚩"),
    ("sunny", "☀️"),
    ("cloud", "☁️"),
    ("umbrella", "☔"),
    ("snowflake", "❄️"),
    ("rainbow", "🌈"),
    ("earth_africa", "🌍"),
    ("sun_with_face", "🌞"),
    ("crescent_moon", "🌙"),
    ("seedling", "🌱"),
    ("evergreen_tree", "🌲"),
    ("rose", "🌹"),
    ("sunflower", "🌻"),
    ("dog", "🐶"),
    ("cat", "🐱"),
    ("unicorn_face", "🦄"),
    ("turtle", "🐢"),
    ("snail", "🐌"),
    ("tiger", "🐯"),
    ("panda_face", "🐼"),
    ("bee", "🐝"),
    ("squirrel", "🐿️"),
    ("chipmunk", "🐿️"),
    ("car", "🚗"),
    ("airplane", "✈️"),
    ("house", "🏠"),
    ("soccer", "⚽"),
    ("dart", "🎯"),
    ("game_die", "🎲"),
    ("video_game", "🎮"),
    ("crown", "👑"),
    ("gem", "💎"),
    ("kiss", "💋"),
    ("ring", "💍"),
    ("baby", "👶"),
    ("selfie", "🤳"),
    ("nail_care", "💅"),
    ("lips", "👄"),
    ("tongue", "👅"),
    ("ear", "👂"),
    ("nose", "👃"),
];

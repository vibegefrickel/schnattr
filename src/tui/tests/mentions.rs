//! The mention list: "@" and letters list the members of the chat in the hint of the bar.

use super::*;
use crate::tui::{app::Mode, mention};

/// The fixture in insert mode, with three members in the open chat.
fn writing() -> (tempfile::TempDir, App) {
    let (dir, mut app) = fixture();
    app.convs[0].participants = fixtures::members(&["Alice Sample", "Anna Example", "Bob"]);
    app.focus = Focus::Composer;
    (dir, app)
}

/// The names of the open list and the selected one, `None` while it is closed.
fn listed_names(app: &App) -> Option<(Vec<String>, usize)> {
    mention::shown(app).map(|s| (s.names.iter().map(|n| (*n).to_owned()).collect(), s.sel))
}

#[test]
fn snapshot_the_hint_lists_the_members_with_the_selection() {
    let (_dir, mut app) = writing();
    press(&mut app, "hi @a");
    handle_key(&mut app, key(KeyCode::Down));
    let s = render(&mut app, 100, 30);
    assert!(s.contains("@ Alice Sample  [Anna Example]"), "{s}");
    insta::assert_snapshot!(s);
}

#[test]
fn up_and_down_move_the_selection_and_stop_at_the_ends() {
    let (_dir, mut app) = writing();
    press(&mut app, "@");
    let names = vec![
        "Bob".to_owned(),
        "Alice Sample".into(),
        "Anna Example".into(),
    ];
    assert_eq!(
        listed_names(&app),
        Some((names.clone(), 0)),
        "an empty query lists all"
    );
    for (code, sel) in [
        (KeyCode::Up, 0),
        (KeyCode::Down, 1),
        (KeyCode::Down, 2),
        (KeyCode::Down, 2),
        (KeyCode::Up, 1),
    ] {
        handle_key(&mut app, key(code));
        assert_eq!(listed_names(&app), Some((names.clone(), sel)));
    }
    assert_eq!(app.composer.field.text(), "@", "the keys moved no cursor");
    // A changed token starts at the best name again.
    press(&mut app, "a");
    assert_eq!(listed_names(&app).map(|(_, sel)| sel), Some(0));
}

#[test]
fn tab_and_enter_put_in_the_name_and_one_space() {
    for pick in [KeyCode::Tab, KeyCode::Enter] {
        let (_dir, mut app) = writing();
        press(&mut app, "hi @anna ex");
        assert_eq!(
            listed_names(&app),
            Some((vec!["Anna Example".to_owned()], 0)),
            "a query with a space"
        );
        handle_key(&mut app, key(pick));
        assert_eq!(app.composer.field.text(), "hi @Anna Example ", "{pick:?}");
        assert_eq!(listed_names(&app), None, "the pick closes the list");
        assert_eq!(app.mode(), Mode::Insert);
        press(&mut app, "x");
        assert_eq!(app.composer.field.text(), "hi @Anna Example x");
    }
}

#[test]
fn esc_closes_the_list_and_a_second_esc_leaves_insert_mode() {
    let (_dir, mut app) = writing();
    press(&mut app, "@b");
    assert!(listed_names(&app).is_some());
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!((listed_names(&app), app.mode()), (None, Mode::Insert));
    assert!(
        !render(&mut app, 100, 30).contains("@ [Bob]"),
        "the hint has no list"
    );
    // A changed token opens the list again.
    press(&mut app, "o");
    assert!(listed_names(&app).is_some());
    handle_key(&mut app, key(KeyCode::Esc));
    handle_key(&mut app, key(KeyCode::Esc));
    assert_ne!(app.mode(), Mode::Insert);
    assert_eq!(app.composer.field.text(), "@bo");
}

#[test]
fn no_list_without_a_match_or_a_word_start() {
    let (_dir, mut app) = writing();
    press(&mut app, "mail@a");
    assert_eq!(listed_names(&app), None, "the @ starts no word");
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "@zz");
    assert_eq!(listed_names(&app), None, "no name matches");
}

#[test]
fn a_name_of_two_members_is_not_listed_because_it_mentions_nobody() {
    use crate::model::Member;
    let (_dir, mut app) = writing();
    app.convs[0].participants = vec![
        Member::new("id-1", "Alex"),
        Member::new("id-2", "Alex"),
        Member::new("id-3", "Alexandra"),
        Member::new("", "Alexis"),
    ];
    press(&mut app, "@ale");
    assert_eq!(
        listed_names(&app),
        Some((vec!["Alexis".to_owned(), "Alexandra".to_owned()], 0)),
        "the shared name goes, a member without an id stays for plain text"
    );
}

#[tokio::test]
async fn enter_with_a_closed_list_sends_as_before() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.convs[0].participants = fixtures::members(&["Bob"]);
    app.focus = Focus::Composer;
    press(&mut app, "hi @bob");
    handle_key(&mut app, key(KeyCode::Esc));
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(
        fake.requests()
            .iter()
            .any(|r| matches!(r, Request::SendText { body, .. } if body == "hi @bob")),
        "{:?}",
        fake.requests()
    );
}

#[test]
fn a_new_token_after_an_esc_lists_the_members_again() {
    let (_dir, mut app) = writing();
    press(&mut app, "@");
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(listed_names(&app), None);
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "@");
    assert_eq!(listed_names(&app).map(|(names, _)| names.len()), Some(3));
}

#[test]
fn the_hint_keeps_a_selection_far_down_the_list_on_screen() {
    let (_dir, mut app) = writing();
    app.convs[0].participants =
        fixtures::members(&["Anna", "Bea", "Carl", "Dora", "Emil", "Finn", "Gina"]);
    press(&mut app, "@");
    for _ in 0..5 {
        handle_key(&mut app, key(KeyCode::Down));
    }
    let s = render(&mut app, 100, 30);
    // Shortest first: Bea, then Anna to Gina. The fifth Down selects Finn.
    assert!(
        s.contains("@ Dora  Emil  [Finn]  Gina") && !s.contains("Bea"),
        "{s}"
    );
}

#[tokio::test]
async fn a_word_that_only_spells_a_name_in_pieces_sends_as_typed() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.convs[0].participants = fixtures::members(&["Herbert Krebs"]);
    app.focus = Focus::Composer;
    press(&mut app, "@here");
    assert_eq!(listed_names(&app), None, "a subsequence lists no name");
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(
        fake.requests()
            .iter()
            .any(|r| matches!(r, Request::SendText { body, .. } if body == "@here")),
        "{:?}",
        fake.requests()
    );
}

#[test]
fn the_list_hides_a_member_whose_name_is_a_network_id() {
    let (_dir, mut app) = writing();
    app.convs[0].participants = fixtures::members(&[
        "PNI:00000000-0000-4000-8000-000000000000",
        "15550000000@lid",
        "Pia Example",
    ]);
    press(&mut app, "@");
    assert_eq!(
        listed_names(&app),
        Some((vec!["Pia Example".to_owned()], 0))
    );
}

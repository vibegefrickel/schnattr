//! Names and pictures of contacts and groups, and the start-up import.

use super::*;

#[test]
fn group_members_share_their_profile_key() {
    let g = group("Example Group", "", &[UUID]);
    let key = member_key(&g, uuid(UUID)).map(|k| k.get_bytes());
    assert_eq!(key, Some([1u8; 32]));
    assert!(member_key(&g, uuid(BOB)).is_none(), "only listed members");
}

#[tokio::test]
async fn names_fall_back_from_contact_to_address_book_profile_and_number() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    let resolve = |id: &str| {
        let sid = aci(id);
        let (manager, ctx, names) = (&manager, &ctx, &names);
        async move { names.resolve(manager, ctx, &sid, own()).await }
    };
    assert_eq!(resolve(OWN).await, ME);
    assert_eq!(resolve(UUID).await, short_id(UUID), "nothing known");
    assert_eq!(resolve(UUID).await, short_id(UUID), "cached");

    names.by_id.clear();
    save_contact(
        &manager,
        &contact(UUID, "  ", Some("+4915100000001"), Vec::new()),
    )
    .await;
    assert_eq!(
        resolve(UUID).await,
        "+4915100000001",
        "the number as last resort"
    );

    names.by_id.clear();
    let key = ProfileKey::create([3u8; 32]);
    let mut store = manager.store().clone();
    let nameless = Profile::default();
    store.save_profile(uuid(UUID), key, nameless).await.unwrap();
    assert_eq!(
        resolve(UUID).await,
        "+4915100000001",
        "a profile without a name"
    );

    names.by_id.clear();
    let profile = Profile {
        name: Some(ProfileName {
            given_name: "Ali".into(),
            family_name: None,
        }),
        ..Default::default()
    };
    store.save_profile(uuid(UUID), key, profile).await.unwrap();
    assert_eq!(resolve(UUID).await, "Ali", "profile name before the number");

    names.by_id.clear();
    ctx.contacts.insert("+4915100000001", "Alice Book");
    assert_eq!(
        resolve(UUID).await,
        "Alice Book",
        "address book before the profile"
    );

    names.by_id.clear();
    save_contact(&manager, &contact(UUID, "Alice", None, Vec::new())).await;
    assert_eq!(
        resolve(UUID).await,
        "Alice",
        "the synced contact name first"
    );
}

fn profile_with_avatar(avatar: Option<&str>) -> Profile {
    Profile {
        avatar: avatar.map(Into::into),
        ..Profile::default()
    }
}

fn versioned(avatars: &Path, stem: &str, remote: &str) -> PathBuf {
    avatars.join(version_name(stem, remote))
}

#[tokio::test]
async fn pictures_are_fetched_once_and_then_read_from_the_media_cache() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let avatars = ctx.media_dir.join("avatars");
    let mut store = manager.store().clone();

    let without_key = contact(UUID, "Alice", None, Vec::new());
    assert_eq!(
        contact_avatar(&manager, &ctx, &without_key).await,
        Picture::default()
    );
    // presage answers from its own store before it asks the network.
    let with_key = contact(UUID, "Alice", None, vec![9u8; 32]);
    let key = ProfileKey::create([9u8; 32]);
    store
        .save_profile(uuid(UUID), key, profile_with_avatar(Some("profiles/face")))
        .await
        .unwrap();
    store
        .save_profile_avatar(uuid(UUID), key, &b"face".to_vec())
        .await
        .unwrap();
    let cached = versioned(&avatars, UUID, "profiles/face");
    let picture = contact_avatar(&manager, &ctx, &with_key).await;
    assert_eq!(picture.path.as_ref(), Some(&cached));
    assert!(!picture.removed);
    assert_eq!(std::fs::read(&cached).unwrap(), b"face");
    // The contact sync of the phone carries a key for few contacts. A key that presage kept
    // from a message of the contact serves as well (`save_profile` stored this one).
    assert_eq!(
        contact_avatar(&manager, &ctx, &without_key).await.path,
        Some(cached.clone()),
        "the stored profile key stands in for the one of the contact sync"
    );

    let g = group("Climbing", "avatar/path", &[UUID]);
    store
        .save_group(GROUP_KEY, group("Climbing", "avatar/path", &[UUID]))
        .await
        .unwrap();
    store
        .save_group_avatar(GROUP_KEY, &b"crowd".to_vec())
        .await
        .unwrap();
    let stem = format!("g-{}", hex::encode(GROUP_KEY));
    let cached_group = versioned(&avatars, &stem, "avatar/path");
    assert_eq!(
        group_avatar(&manager, &ctx, &GROUP_KEY, &g).await.path,
        Some(cached_group.clone())
    );
    assert_eq!(std::fs::read(&cached_group).unwrap(), b"crowd");
    let no_picture = group("Climbing", "", &[UUID]);
    assert_eq!(
        group_avatar(&manager, &ctx, &GROUP_KEY, &no_picture).await,
        Picture {
            path: None,
            removed: true
        },
        "no picture is announced as removed, which the store clears idempotently"
    );
    assert!(!cached_group.exists());

    // describe_thread picks both up.
    store
        .save_group(GROUP_KEY, group("Climbing", "avatar/path", &[UUID]))
        .await
        .unwrap();
    // A saved group replaces its row, and the cascade deletes the cached picture of presage.
    store
        .save_group_avatar(GROUP_KEY, &b"crowd".to_vec())
        .await
        .unwrap();
    save_contact(&manager, &with_key).await;
    let names = Names::default();
    let dm = describe_thread(&manager, &ctx, &names, own(), &Thread::Contact(aci(UUID))).await;
    assert_eq!((dm.avatar, dm.avatar_removed), (Some(cached), false));
    let grp = describe_thread(&manager, &ctx, &names, own(), &Thread::Group(GROUP_KEY)).await;
    assert_eq!(grp.avatar, Some(cached_group));
}

#[tokio::test]
async fn group_members_are_named_from_the_local_stores_without_us() {
    const PROFILED: &str = "c0ffee00-2222-4222-8333-444455556666";
    const UNKNOWN: &str = "c0ffee00-3333-4222-8333-444455556666";
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let mut store = manager.store().clone();
    let members = [UUID, OWN, BOB, PROFILED, UNKNOWN];
    store
        .save_group(GROUP_KEY, group("Climbing", "", &members))
        .await
        .unwrap();
    save_contact(&manager, &contact(UUID, "Alice", None, Vec::new())).await;
    let bob = contact(BOB, " ", Some("+4915100000002"), Vec::new());
    save_contact(&manager, &bob).await;
    ctx.contacts.insert("+4915100000002", "Bob Book");
    let profile = Profile {
        name: Some(ProfileName {
            given_name: "Carol".into(),
            family_name: None,
        }),
        ..Default::default()
    };
    // The group fixture shares the key `[1; 32]` for each member.
    let key = ProfileKey::create([1u8; 32]);
    store
        .save_profile(uuid(PROFILED), key, profile)
        .await
        .unwrap();
    let names = Names::default();
    let grp = describe_thread(&manager, &ctx, &names, own(), &Thread::Group(GROUP_KEY)).await;
    assert_eq!(
        crate::model::fixtures::names_of(&grp.participants),
        ["Alice", "Bob Book", "Carol", &short_id(UNKNOWN)],
        "names in member order, the short id without a stored name"
    );
    assert_eq!(grp.participants_count, Some(5), "the count includes us");
    let unknown = aci(UNKNOWN).service_id_string();
    assert!(
        names.by_id.get(&unknown).is_none(),
        "a short id is not cached, so a message of the member still resolves the name"
    );
}

#[test]
fn picture_files_are_named_after_the_version() {
    let a = version_name("g-ab", "groups/one");
    assert_eq!(a, version_name("g-ab", "groups/one"), "stable");
    assert_ne!(a, version_name("g-ab", "groups/two"));
    assert!(a.starts_with("g-ab-"));
    assert_eq!(
        Path::new(&a).extension().and_then(|e| e.to_str()),
        Some("img")
    );
    assert_eq!(a.len(), "g-ab-".len() + 16 + ".img".len());
}

#[tokio::test]
async fn a_changed_picture_gets_a_new_file_and_the_old_one_goes() {
    let dir = tempfile::tempdir().unwrap();
    let avatars = dir.path().join("avatars");
    let fetch = |bytes: &'static [u8]| async move || Ok(Some(bytes.to_vec()));
    let stem = "g-ab";

    let first = settle_picture(dir.path(), stem, "cdn/one", fetch(b"one")).await;
    let one = versioned(&avatars, stem, "cdn/one");
    assert_eq!(first.path.as_ref(), Some(&one));
    // Same version: read from the cache, no fetch.
    let again = settle_picture(dir.path(), stem, "cdn/one", async || {
        anyhow::bail!("must not be called")
    })
    .await;
    assert_eq!(again.path.as_ref(), Some(&one));

    // Steady state: a current file means no directory scan, so a stray file survives.
    std::fs::write(avatars.join(format!("{stem}-stray.img")), b"stray").unwrap();
    settle_picture(dir.path(), stem, "cdn/one", fetch(b"one")).await;
    assert!(avatars.join(format!("{stem}-stray.img")).exists());
    std::fs::remove_file(avatars.join(format!("{stem}-stray.img"))).unwrap();

    // Files of other pictures stay out of it.
    std::fs::write(avatars.join("g-abc-0000000000000000.img"), b"other").unwrap();

    let second = settle_picture(dir.path(), stem, "cdn/two", fetch(b"two")).await;
    let two = versioned(&avatars, stem, "cdn/two");
    assert_eq!(
        second,
        Picture {
            path: Some(two.clone()),
            removed: false
        }
    );
    assert_eq!(std::fs::read(&two).unwrap(), b"two");
    assert!(!one.exists());
    assert!(avatars.join("g-abc-0000000000000000.img").exists());

    // A failed fetch of a new version keeps the old file.
    let failed = settle_picture(dir.path(), stem, "cdn/three", async || {
        anyhow::bail!("offline")
    })
    .await;
    assert_eq!(failed, Picture::default());
    assert!(two.exists());

    // The network dropped the picture.
    let gone = settle_picture(dir.path(), stem, "", fetch(b"never")).await;
    assert_eq!(
        gone,
        Picture {
            path: None,
            removed: true
        }
    );
    assert!(!two.exists());
    assert!(avatars.join("g-abc-0000000000000000.img").exists());
}

// --- import ---

#[tokio::test]
async fn import_announces_named_contacts_and_groups_with_their_history() {
    let (ctx, mut rx, dir) = context();
    let manager = manager(dir.path()).await;
    for c in [
        contact(UUID, "Alice", None, Vec::new()),
        contact(BOB, "", None, Vec::new()),
        contact(OWN, "Me", None, Vec::new()),
    ] {
        save_contact(&manager, &c).await;
    }
    let store = manager.store();
    store
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID]))
        .await
        .unwrap();
    let recent = now_ts() - 60_000;
    let alice = Thread::Contact(aci(UUID));
    store
        .save_message(&alice, data(UUID, recent, text("recent")))
        .await
        .unwrap();
    store
        .save_message(&alice, data(UUID, 1_000, text("years old")))
        .await
        .unwrap();
    store
        .save_message(
            &Thread::Group(GROUP_KEY),
            data(UUID, recent + 1, group_dm("hi all")),
        )
        .await
        .unwrap();

    let names = Names::default();
    import(&manager, &ctx, &names, own()).await.unwrap();
    let events = drain_events(&mut rx);
    assert_eq!(events.len(), 6, "{events:?}");
    assert_eq!(conversation(&events[0]).title, "Alice");
    assert_eq!(
        message(&events[1]).body,
        "years old",
        "oldest first, no history window"
    );
    assert_eq!(message(&events[2]).body, "recent");
    assert_eq!(conversation(&events[3]).title, "Climbing");
    assert_eq!(message(&events[4]).body, "hi all");
    assert!(
        matches!(&events[5], Event::Log(l) if l == "signal: imported 3 items from 2 threads"),
        "{events:?}"
    );
    assert!(!names.announce(UUID), "imported threads count as announced");
    assert!(
        names.by_id.get(BOB).is_none(),
        "nameless contacts are forgotten"
    );
    assert!(names.announce(BOB), "and announced when they write");

    let threads = conversations(&manager, &ctx, &names, own()).await.unwrap();
    assert_eq!(threads.len(), 2);
}

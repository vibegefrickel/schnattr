//! The store probes and the command handler, up to the network.

use super::*;

#[tokio::test]
async fn store_opens_in_a_fresh_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("accounts/signal/store.db");
    open_store(&path).await.unwrap();
    assert!(path.exists());

    let blocked = dir.path().join("file");
    std::fs::write(&blocked, b"").unwrap();
    assert!(
        open_store(&blocked.join("store.db")).await.is_err(),
        "parent is a file"
    );
}

#[tokio::test]
async fn accounts_without_a_store_or_registration_ask_for_a_login() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing/signal.db");
    let (events, err) = start_and_shutdown(
        SignalAdapter {
            store_path: missing.clone(),
        },
        Network::Signal,
        UUID,
    )
    .await;
    assert!(
        matches!(
            &events[..],
            [
                Event::State(ConnState::Connecting),
                Event::LoginRequired,
                Event::State(ConnState::LoggedOut)
            ]
        ),
        "{events:?}"
    );
    assert!(is_permanent(&err));
    assert!(err.to_string().contains("not linked"), "{err:#}");
    assert!(
        !missing.exists(),
        "a missing store is not created by the adapter"
    );

    // An empty store (created by a login that never finished) counts as not linked too.
    let empty = dir.path().join("signal.db");
    open_store(&empty).await.unwrap();
    let (events, _) =
        start_and_shutdown(SignalAdapter { store_path: empty }, Network::Signal, UUID).await;
    assert!(
        matches!(events.last(), Some(Event::State(ConnState::LoggedOut))),
        "{events:?}"
    );
}

// --- the command handler, up to the network ---

#[tokio::test]
async fn a_linked_store_loads_a_manager() {
    let dir = tempfile::tempdir().unwrap();
    let registered = manager(dir.path()).await;
    drop(registered);
    let loaded = load_manager(&dir.path().join("signal.db")).await.unwrap();
    assert_eq!(loaded.unwrap().registration_data().service_ids.aci, own());
}

#[tokio::test]
async fn commands_that_fail_before_the_network_answer_with_the_error() {
    // Uploads and downloads answer from the `LocalSet` of the Signal thread.
    tokio::task::LocalSet::new()
        .run_until(Box::pin(commands_fail_before_the_network()))
        .await;
}

/// The body of the test above, on a `LocalSet`.
async fn commands_fail_before_the_network() {
    let (ctx, mut rx, dir) = context();
    let mut handler = Handler::new(manager(dir.path()).await, ctx.clone(), own());
    let conv = ConvId::new("signal", UUID);
    let bad_conv = ConvId::new("signal", "nobody");
    let msg = format!("signal:{UUID}:1600");

    let answer = handler
        .send_text(SendText::new(bad_conv.clone(), "hi"))
        .await;
    assert!(answer.is_err(), "no Signal thread");

    let missing = dir.path().join("missing.jpg");
    let file = SendFile {
        path: missing,
        ..SendFile::new(conv.clone(), "")
    };
    let answer = handler.send_file(file).await.answered().await;
    let err = answer.unwrap_err();
    assert!(err.to_string().contains("missing.jpg"), "{err:#}");

    let mut att = Attachment::new("signal:x:1:a0".into(), "image/png");
    let answer = handler.download(att.clone()).await.answered().await;
    assert!(answer.is_err(), "no pointer");
    att.remote_ref = Some(BASE64_STANDARD.encode(AttachmentPointer::default().encode_to_vec()));
    let answer = handler.download(att).await.answered().await;
    assert!(answer.is_err(), "a pointer without digest");

    let reaction = React {
        conv: conv.clone(),
        message_id: msg.clone(),
        sender_id: "nobody".into(),
        emoji: "👍".into(),
        remove: false,
    };
    let answer = handler.react(reaction).await;
    let err = answer.unwrap_err();
    assert!(is_permanent(&err) && err.to_string().contains("has no known author"));

    let answer = handler
        .edit(bad_conv, msg.clone(), "x".into(), Vec::new())
        .await;
    assert!(is_permanent(&answer.unwrap_err()));

    let answer = handler.delete(conv.clone(), "garbage".into()).await;
    assert!(is_permanent(&answer.unwrap_err()));

    // Receipts for our own messages only: nothing to send, so nothing stays owed.
    let answer = handler
        .mark_read(MarkRead::new(conv, vec![receipt(ME, 1_600)], true))
        .await;
    answer.unwrap();
    assert!(
        drain_events(&mut rx).is_empty(),
        "no failed command emits anything"
    );
}

#[tokio::test]
async fn a_download_answers_later_and_reads_pass_while_it_runs() {
    let (ctx, _rx, dir) = context();
    let wire = Wire::new(dir.path()).await;
    let release = Arc::clone(&wire.downloads);
    let mut handler = Handler::new(wire, ctx, own());
    let (cmds, rx) = mpsc::channel(8);
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let serving = tokio::task::spawn_local(async move {
                common::run_commands(rx, &mut handler).await.unwrap();
                handler
            });
            let attachment = Attachment::new("signal:x:1:a0".into(), "image/png");
            let (reply, mut downloaded) = oneshot::channel();
            let download = Command::Download {
                attachment: attachment.clone(),
                reply,
            };
            cmds.send(download).await.unwrap();
            let (reply, read) = oneshot::channel();
            let read_up_to = MarkRead::new(
                ConvId::new("signal", UUID),
                vec![receipt(UUID, 1_600)],
                true,
            );
            cmds.send(Command::MarkRead(read_up_to, reply))
                .await
                .unwrap();
            read.await.unwrap().unwrap();
            assert!(downloaded.try_recv().is_err(), "the download still runs");

            let (reply, twice) = oneshot::channel();
            let again = Command::Download {
                attachment: attachment.clone(),
                reply,
            };
            cmds.send(again).await.unwrap();
            let err = twice.await.unwrap().unwrap_err();
            assert_eq!(err.to_string(), STILL_DOWNLOADING, "one download per file");

            release.notify_one();
            let path = downloaded.await.unwrap().unwrap();
            assert_eq!(path, PathBuf::from("signal:x:1:a0"));
            release.notify_one();
            let (reply, later) = oneshot::channel();
            cmds.send(Command::Download { attachment, reply })
                .await
                .unwrap();
            later
                .await
                .unwrap()
                .expect("the ended download freed the file");

            cmds.send(Command::Shutdown).await.unwrap();
            let handler = serving.await.unwrap();
            let sent = &handler.manager.inner.sent;
            assert!(sent.iter().any(|(to, ..)| to == UUID), "{sent:?}");
        })
        .await;
}

#[tokio::test]
async fn a_stop_waits_briefly_for_transfers_then_cuts_them() {
    let (ctx, _rx, dir) = context();
    let wire = Wire::new(dir.path()).await;
    let release = Arc::clone(&wire.downloads);
    let mut handler = Handler::new(wire, ctx, own());
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            release.notify_one();
            let quick = Attachment::new("signal:x:1:a0".into(), "image/png");
            let quick = handler.download(quick).await;
            let started = std::time::Instant::now();
            handler.finish_transfers().await;
            assert!(
                started.elapsed() < TRANSFERS_GRACE,
                "an ended transfer ends the wait"
            );
            quick.answered().await.expect("it ends within the grace");

            let stuck = Attachment::new("signal:x:2:a0".into(), "image/png");
            let Reply::Later(stuck) = handler.download(stuck).await else {
                panic!("a download answers later");
            };
            let started = std::time::Instant::now();
            handler.finish_transfers().await;
            assert!(started.elapsed() >= TRANSFERS_GRACE);
            assert!(stuck.await.is_err(), "cut: the caller hears it at once");
            assert!(
                handler.downloading.borrow().is_empty(),
                "a cut download frees its file"
            );
        })
        .await;
}

/// Counts the message sends that run at the same time.
#[derive(Clone)]
struct Overlap {
    wire: Wire,
    running: Rc<Cell<u32>>,
    most: Rc<Cell<u32>>,
}

impl Overlap {
    /// One send that takes a moment, as a network send does.
    async fn send(&self) -> anyhow::Result<()> {
        self.running.set(self.running.get() + 1);
        self.most.set(self.most.get().max(self.running.get()));
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.running.set(self.running.get() - 1);
        Ok(())
    }
}

impl Transport for Overlap {
    fn contents(&self) -> &SqliteStore {
        self.wire.contents()
    }

    async fn to_contact(&mut self, _: ServiceId, _: ContentBody, _: u64) -> anyhow::Result<()> {
        self.send().await
    }

    async fn to_group(&mut self, _: &[u8; 32], _: ContentBody, _: u64) -> anyhow::Result<()> {
        self.send().await
    }

    async fn upload(&mut self, path: &Path, voice: bool) -> anyhow::Result<Vec<AttachmentPointer>> {
        self.wire.upload(path, voice).await
    }

    async fn download(&self, ctx: &AdapterContext, att: &Attachment) -> anyhow::Result<PathBuf> {
        self.wire.download(ctx, att).await
    }

    async fn unlink(&mut self) -> anyhow::Result<()> {
        self.wire.unlink().await
    }
}

#[tokio::test]
async fn clones_of_the_send_side_send_one_message_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let most = Rc::new(Cell::new(0));
    let overlap = Overlap {
        wire: Wire::new(dir.path()).await,
        running: Rc::default(),
        most: Rc::clone(&most),
    };
    let mut first = OneAtATime::new(overlap);
    let mut second = first.clone();
    let body = || ContentBody::NullMessage(NullMessage::default());
    let (a, b) = tokio::join!(
        first.to_contact(aci(UUID), body(), 1),
        second.to_group(&[0; 32], body(), 2),
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(most.get(), 1, "the second send waits for its turn");
}

#[test]
fn a_panic_on_the_signal_thread_becomes_an_error() {
    assert_eq!(without_panic(|| Ok(())).ok(), Some(()));
    let err = without_panic(|| panic!("boom")).unwrap_err();
    assert_eq!(err.to_string(), "panicked: boom");
}

#[tokio::test]
async fn the_link_probe_tells_a_registered_store_from_a_fresh_or_locked_one() {
    use presage::store::Store as _;
    use sqlx::Connection as _;
    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("fresh.db");
    let store = open_store(&fresh).await.unwrap();
    // A dropped pool closes its connections later, and the switch out of WAL needs the file alone.
    store.close().await.unwrap();
    assert!(
        !is_linked(&fresh).await.unwrap(),
        "an unlinked start creates the tables without a registration"
    );
    // presage keeps the store in WAL mode, where a writer never blocks the read-only probe:
    // beside a running daemon the probe answers. Rollback-journal mode shows the locked case.
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&fresh)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
    let mut conn = sqlx::SqliteConnection::connect_with(&opts).await.unwrap();
    sqlx::query("INSERT INTO kv (key, value) VALUES ('registration', x'00')")
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(is_linked(&fresh).await.unwrap());
    // A store that a writer holds is unknown, not "not linked".
    sqlx::raw_sql("BEGIN EXCLUSIVE")
        .execute(&mut conn)
        .await
        .unwrap();
    let locked = is_linked(&fresh).await.unwrap_err();
    assert!(format!("{locked:#}").contains("locked"), "{locked:#}");
    is_linked(&dir.path().join("none.db")).await.unwrap_err();
}

#[tokio::test]
async fn a_chat_delete_goes_to_our_own_devices_as_a_delete_for_me_sync() {
    use presage::libsignal_service::proto::{
        addressable_message::Author, conversation_identifier::Identifier, sync_message,
    };
    let (_ctx, _rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let me = Uuid::parse_str(OWN).unwrap();
    let conv = ConvId::new("signal", UUID);
    let theirs = Message::new(
        format!("signal:{UUID}:2000"),
        conv.clone(),
        2000,
        crate::model::Author::of(false, "Alice", UUID),
        MsgKind::Text,
        "hi".into(),
    );
    let ours = Message::own(
        conv.clone(),
        format!("signal:{UUID}:1000"),
        1000,
        "hello".into(),
        None,
        Vec::new(),
    );
    // Without a message to name (an empty chat, only queued sends), the adapter sends nothing.
    assert!(
        !commands::delete_for_me(&mut wire, me, &conv, &[])
            .await
            .unwrap()
    );
    assert!(wire.sent.is_empty());
    assert!(
        commands::delete_for_me(&mut wire, me, &conv, &[theirs, ours])
            .await
            .unwrap()
    );

    let (body, _) = wire.single(OWN);
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(delete)),
        ..
    }) = body
    else {
        panic!("{body:?}")
    };
    let [whole] = &delete.conversation_deletes[..] else {
        panic!("{delete:?}")
    };
    assert_eq!(whole.is_full_delete, Some(true));
    assert_eq!(
        whole
            .conversation
            .as_ref()
            .and_then(|c| c.identifier.clone()),
        Some(Identifier::ThreadServiceId(UUID.into()))
    );
    let named: Vec<_> = whole
        .most_recent_messages
        .iter()
        .map(|m| (m.author.clone(), m.sent_timestamp))
        .collect();
    assert_eq!(
        named,
        [
            (Some(Author::AuthorServiceId(UUID.into())), Some(2000)),
            (Some(Author::AuthorServiceId(OWN.into())), Some(1000)),
        ]
    );
    assert_eq!(
        whole.most_recent_non_expiring_messages,
        whole.most_recent_messages
    );
}

#[tokio::test]
async fn blocks_and_unblocks_go_to_our_own_devices_as_message_request_syncs() {
    use presage::libsignal_service::proto::sync_message::{self, message_request_response::Type};
    let (_ctx, _rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let me = Uuid::parse_str(OWN).unwrap();
    let contact = ConvId::new("signal", UUID);
    commands::message_request(&mut wire, me, &contact, Type::Block)
        .await
        .unwrap();
    let group = ConvId::new("signal", format!("g:{}", "ab".repeat(32)));
    commands::message_request(&mut wire, me, &group, Type::Accept)
        .await
        .unwrap();
    let syncs: Vec<_> = wire
        .sent
        .iter()
        .map(|(to, body, _)| {
            assert_eq!(to, OWN, "a sync goes to our own devices");
            let ContentBody::SynchronizeMessage(SyncMessage {
                content: Some(sync_message::Content::MessageRequestResponse(r)),
                ..
            }) = body
            else {
                panic!("{body:?}")
            };
            r.clone()
        })
        .collect();
    assert_eq!(syncs[0].thread_aci.as_deref(), Some(UUID));
    assert_eq!(syncs[0].r#type, Some(Type::Block as i32));
    assert!(syncs[0].group_id.is_none());
    assert_eq!(
        syncs[1].group_id.as_ref().map(Vec::len),
        Some(32),
        "the group identifier"
    );
    assert_eq!(syncs[1].r#type, Some(Type::Accept as i32));
}

#[test]
fn only_an_unregistered_recipient_is_refused_for_good() {
    use presage::libsignal_service::sender::MessageSenderError;
    type Refused = presage::Error<std::io::Error>;
    let service_id = ServiceId::parse_from_service_id_string(UUID).unwrap();
    let unregistered =
        Refused::MessageSenderError(Box::new(MessageSenderError::NotFound { service_id }));
    assert!(is_permanent(&send::refusal(unregistered)));
    let other = Refused::MessageSenderError(Box::new(MessageSenderError::NoMessagesToSend));
    assert!(!is_permanent(&send::refusal(other)), "a retry can work");
}

#[tokio::test]
async fn a_block_of_a_phone_number_identity_or_a_bad_chat_is_permanent_and_sends_nothing() {
    use presage::libsignal_service::proto::sync_message::message_request_response::Type;
    let (_ctx, _rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let me = Uuid::parse_str(OWN).unwrap();
    for remote in [format!("PNI:{BOB}"), "not a service id".to_owned()] {
        let conv = ConvId::new("signal", remote);
        let err = commands::message_request(&mut wire, me, &conv, Type::Block)
            .await
            .unwrap_err();
        assert!(is_permanent(&err), "{err:#}");
    }
    assert!(wire.sent.is_empty());
}

#[tokio::test]
async fn a_group_delete_names_the_group_in_the_sync() {
    use presage::libsignal_service::proto::{conversation_identifier::Identifier, sync_message};
    let (_ctx, _rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let me = Uuid::parse_str(OWN).unwrap();
    let conv = ConvId::new("signal", format!("g:{}", "ab".repeat(32)));
    let ours = Message::own(
        conv.clone(),
        format!("signal:{}:1000", conv.remote),
        1000,
        "bye".into(),
        None,
        Vec::new(),
    );
    assert!(
        commands::delete_for_me(&mut wire, me, &conv, &[ours])
            .await
            .unwrap()
    );
    let (body, _) = wire.single(OWN);
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(delete)),
        ..
    }) = body
    else {
        panic!("{body:?}")
    };
    let identifier = delete.conversation_deletes[0]
        .conversation
        .as_ref()
        .and_then(|c| c.identifier.clone());
    let Some(Identifier::ThreadGroupId(id)) = identifier else {
        panic!("{identifier:?}")
    };
    assert_eq!(id.len(), 32, "the group identifier");

    let bad = ConvId::new("signal", "g:zz");
    let ours = Message::own(
        bad.clone(),
        "signal:g:zz:1".into(),
        1,
        "x".into(),
        None,
        Vec::new(),
    );
    let before = wire.sent.len();
    let err = commands::delete_for_me(&mut wire, me, &bad, &[ours])
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(wire.sent.len(), before);
}

#[tokio::test]
async fn an_upload_of_a_missing_file_fails_on_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path()).await;
    let err = media::upload(&manager, &dir.path().join("gone.pdf"), false)
        .await
        .unwrap_err();
    assert!(err.to_string().starts_with("read "), "{err:#}");
}

//! File and picture transfers, the media policy and the fetches that go wrong.

use super::*;

#[tokio::test]
async fn downloads_send_the_token_to_slack_only_and_refuse_login_pages() {
    let routes = Routes::start().await;
    let (state, _rx, dir) = state(&routes, own_file());
    let base = routes.base.clone();
    let media = dir.path().join("media");
    routes.on(
        "/files/f1/report.pdf",
        typed(200, "application/pdf", "%PDF"),
    );
    let report = file_attachment(
        "slack.acme:C1:1712345678.123456:a0",
        "application/pdf",
        "report.pdf",
        &format!("F1 {base}files/f1/report.pdf"),
    );
    let path = state.download(&report).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"%PDF");
    assert!(
        common::quarantine_of(&path).is_some_and(|value| value.ends_with(";schnattr;")),
        "Gatekeeper checks the downloaded file"
    );
    assert_eq!(
        path,
        common::media_path(
            &media,
            "slack.acme:C1:1712345678.123456",
            0,
            Some("report.pdf"),
            "application/pdf"
        )
    );
    let request = routes.requests().pop().unwrap();
    assert!(
        request.starts_with("get /files/f1/report.pdf "),
        "{request}"
    );
    assert!(
        request.contains("authorization: bearer xoxp-user"),
        "{request}"
    );
    assert_eq!(state.download(&report).await.unwrap(), path, "cached");
    assert_eq!(routes.requests().len(), 1);

    routes.on(
        "/files/f2/secret.pdf",
        typed(200, "text/html; charset=utf-8", "<html>sign in</html>"),
    );
    let secret = file_attachment(
        "slack.acme:C1:1712345679.000000:a0",
        "application/pdf",
        "secret.pdf",
        &format!("F2 {base}files/f2/secret.pdf"),
    );
    let err = state.download(&secret).await.unwrap_err();
    assert!(err.to_string().contains("login page"), "{err:#}");
    assert!(!is_permanent(&err), "the user can try again");
    assert_eq!(
        std::fs::read_dir(&media).unwrap().count(),
        1,
        "no file, no temporary file"
    );

    // Slack Connect files name their URL in files.info only.
    routes.ok(
        "files.info",
        r#"{"ok":true,"file":{"id":"F3","url_private_download":"BASEfiles/f3/a.txt"}}"#,
    );
    routes.on("/files/f3/a.txt", typed(200, "text/plain", "hello"));
    let connect = file_attachment(
        "slack.acme:C1:1712345680.000000:a1",
        "text/plain",
        "a.txt",
        "F3 ",
    );
    let path = state.download(&connect).await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"hello");

    let elsewhere = file_attachment(
        "slack.acme:C1:1712345681.000000:a0",
        "text/plain",
        "x.txt",
        "F4 https://files.example.org/x.txt",
    );
    assert!(is_permanent(&state.download(&elsewhere).await.unwrap_err()));
    let bare = Attachment::new("slack.acme:C1:1712345682.000000:a0".into(), "text/plain");
    assert!(is_permanent(&state.download(&bare).await.unwrap_err()));
    assert_eq!(routes.requests().len(), 4, "the token stays with Slack");
}

#[tokio::test]
async fn live_files_are_fetched_whole_up_to_the_live_limit() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    let json = r#"{"type":"message","subtype":"file_share","channel":"C1","user":"U1","text":"",
        "ts":"1712345900.000100","files":[{"id":"F3","name":"report.pdf",
        "mimetype":"application/pdf","size":3,"url_private_download":"BASEfiles/f3/report.pdf"}]}"#
        .replace("BASE", &routes.base);
    routes.on("/files/f3/report.pdf", typed(200, "application/pdf", "pdf"));
    state.on_event(event(&json)).await;
    let page: Vec<MessageJson> = vec![serde_json::from_str(&json).unwrap()];
    state
        .emit_page("C1", &page, Priority::User, Media::Page)
        .await;
    let events = drain_events(&mut rx);
    let fetched: Vec<bool> = messages(&events)
        .iter()
        .map(|m| m.attachments[0].local_path.is_some())
        .collect();
    assert_eq!(
        fetched,
        [true, false],
        "a start-up page fetches pictures only"
    );
}

#[test]
fn downloads_get_time_by_their_size() {
    assert_eq!(download_timeout(Some(0)), Duration::from_secs(60));
    assert_eq!(
        download_timeout(Some(600 * 64 * 1024)),
        Duration::from_mins(11)
    );
    assert_eq!(download_timeout(None), Duration::from_secs(600));
}

#[tokio::test]
async fn a_live_file_arrives_as_a_pointer_first_and_fetched_right_after() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    // A state that knows itself fetches off the worker, as the daemon's does.
    let state = Arc::try_unwrap(state)
        .ok()
        .expect("sole owner")
        .into_shared();
    state.known.lock().unwrap().insert("C1".to_owned());
    state
        .file
        .lock()
        .unwrap()
        .conversations
        .insert("C1".to_owned(), Progress::default());
    follow(&state, &["C1"]);
    let json = r#"{"type":"message","subtype":"file_share","channel":"C1","user":"U1","text":"",
        "ts":"1712345900.000100","files":[{"id":"F3","name":"report.pdf",
        "mimetype":"application/pdf","size":3,"url_private_download":"BASEfiles/f3/report.pdf"}]}"#
        .replace("BASE", &routes.base);
    routes.on("/files/f3/report.pdf", typed(200, "application/pdf", "pdf"));
    state.on_event(event(&json)).await;
    let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let Event::Message(pointer) = first.event else {
        panic!("{first:?}")
    };
    assert!(
        pointer.attachments[0].local_path.is_none(),
        "the pointer comes first"
    );
    let second = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let Event::Message(fetched) = second.event else {
        panic!("{second:?}")
    };
    assert_eq!(fetched.id, pointer.id);
    assert!(fetched.attachments[0].local_path.is_some(), "then the file");
}

/// A server that answers one request with the raw bytes `reply`, then closes. The base URL
/// ends in a slash.
async fn raw_once(reply: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the client can close the connection first, and the test checks the client side only"
        )]
        let _ = socket.write_all(&reply).await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the client can close the connection first, and the test checks the client side only"
        )]
        let _ = socket.shutdown().await;
    });
    base
}

#[tokio::test]
async fn a_file_error_status_or_a_redirect_away_is_reported_and_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out/a.bin");
    let base = raw_once(typed(404, "text/plain", "gone").into_bytes()).await;
    let err = api(&base)
        .download(&format!("{base}f/a.bin"), &path, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("HTTP 404"), "{err:#}");

    // A redirect to another host: the client does not send the token there.
    let elsewhere = raw_once(typed(200, "text/plain", "secret").into_bytes()).await;
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nlocation: {elsewhere}x\r\ncontent-length: 0\r\n\
         connection: close\r\n\r\n"
    );
    let base = raw_once(redirect.into_bytes()).await;
    let err = api(&base)
        .download(&format!("{base}f/a.bin"), &path, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("elsewhere"), "{err:#}");
    assert!(!path.exists());
}

#[tokio::test]
async fn a_download_declared_too_large_is_refused_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let size = common::EXPLICIT_DOWNLOAD_LIMIT + 1;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\n\
         content-length: {size}\r\nconnection: close\r\n\r\n"
    );
    let base = raw_once(head.into_bytes()).await;
    let err = api(&base)
        .download(&format!("{base}f/big.bin"), &path, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(err.to_string().contains("too large"), "{err:#}");
    assert!(!path.exists());
    let left = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(left, 0, "nothing is written");
}

#[tokio::test]
async fn a_download_that_breaks_off_leaves_neither_the_file_nor_its_part() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cut.bin");
    // The head promises 100 bytes, and 10 come.
    let mut reply = b"HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\n\
        content-length: 100\r\nconnection: close\r\n\r\n"
        .to_vec();
    reply.extend_from_slice(b"0123456789");
    let base = raw_once(reply).await;
    let err = api(&base)
        .download(&format!("{base}f/cut.bin"), &path, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("write"), "{err:#}");
    assert!(!path.exists(), "never looks complete");
    let left = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(left, 0, "the temporary file is removed");
}

#[tokio::test]
async fn a_picture_above_the_limit_is_not_cached_however_it_is_announced() {
    let base = raw_once(typed(200, "image/png", "tiny").into_bytes()).await;
    let small = api(&base).picture(&format!("{base}p.png")).await.unwrap();
    assert_eq!(small.as_deref(), Some(&b"tiny"[..]));

    let limit = usize::try_from(session::PICTURE_LIMIT).unwrap();
    let over = "x".repeat(limit + 1);
    // Declared: the length header says it.
    let base = raw_once(typed(200, "image/png", &over).into_bytes()).await;
    assert!(
        api(&base)
            .picture(&format!("{base}p.png"))
            .await
            .unwrap()
            .is_none()
    );
    // Not declared: the client counts the body as it comes, until the server closes.
    let mut reply =
        b"HTTP/1.1 200 OK\r\ncontent-type: image/png\r\nconnection: close\r\n\r\n".to_vec();
    reply.extend_from_slice(over.as_bytes());
    let base = raw_once(reply).await;
    assert!(
        api(&base)
            .picture(&format!("{base}p.png"))
            .await
            .unwrap()
            .is_none()
    );

    // A body of exactly the limit still fits, declared or not.
    let exact = "x".repeat(limit);
    let base = raw_once(typed(200, "image/png", &exact).into_bytes()).await;
    let got = api(&base).picture(&format!("{base}p.png")).await.unwrap();
    assert_eq!(got.map(|bytes| bytes.len()), Some(limit));
    let mut reply =
        b"HTTP/1.1 200 OK\r\ncontent-type: image/png\r\nconnection: close\r\n\r\n".to_vec();
    reply.extend_from_slice(exact.as_bytes());
    let base = raw_once(reply).await;
    let got = api(&base).picture(&format!("{base}p.png")).await.unwrap();
    assert_eq!(got.map(|bytes| bytes.len()), Some(limit));
}

#[test]
fn the_skipped_item_warning_names_the_type_without_its_path() {
    assert_eq!(session::short_type::<MessageJson>(), "MessageJson");
    assert_eq!(session::short_type::<u8>(), "u8");
}

/// A shared file as the message `json` of `ts`, and its files, with `BASE` filled in.
fn shared_file(base: &str, file: &str) -> (Message, Vec<FileJson>) {
    let file = file.replace("BASE", base);
    let json = format!(
        r#"{{"subtype":"file_share","user":"U1","text":"","ts":"1712345900.000100","files":[{file}]}}"#
    );
    let msg = convert(&directory(), &json).unwrap();
    (msg, serde_json::from_str(&format!("[{file}]")).unwrap())
}

#[tokio::test]
async fn a_page_leaves_a_file_it_does_not_fetch_whole_for_a_download() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let (msg, files) = shared_file(
        &routes.base,
        r#"{"id":"F1","name":"deck.pdf","mimetype":"application/pdf","size":10,
            "url_private_download":"BASEfiles/f1/deck.pdf",
            "thumb_480":"BASEfiles/f1/deck_480.jpg"}"#,
    );
    let msg = state.with_media(msg, &files, false).await;
    assert!(
        msg.attachments[0].local_path.is_none(),
        "the pdf waits for a download"
    );
    assert!(routes.requests().is_empty(), "no preview either");
}

#[tokio::test]
async fn a_live_file_that_cannot_be_fetched_stays_a_pointer() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let (msg, files) = shared_file(
        &routes.base,
        r#"{"id":"F3","name":"c.txt","mimetype":"text/plain","size":3,
            "url_private_download":"BASEfiles/f3/c.txt"}"#,
    );
    routes.on("/files/f3/c.txt", typed(404, "text/plain", "gone"));
    let msg = state.with_media(msg, &files, true).await;
    let att = &msg.attachments[0];
    assert!(att.local_path.is_none());
    assert_eq!(routes.requests().len(), 1, "one try, then on demand");
}

#[tokio::test]
async fn a_file_without_a_download_address_is_refused_for_good() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    routes.ok("files.info", r#"{"ok":true,"file":{"id":"F5"}}"#);
    let att = file_attachment(
        "slack.acme:C1:1712345690.000000:a0",
        "text/plain",
        "a.txt",
        "F5 ",
    );
    let err = state.download(&att).await.unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(
        err.to_string().contains("no download for file F5"),
        "{err:#}"
    );
}

#[test]
fn a_document_without_a_link_is_listed_by_its_title() {
    let files: Vec<FileJson> = serde_json::from_str(
        r#"[{"id":"F1","title":"Plan","filetype":"canvas"},{"id":"F2","filetype":"list"}]"#,
    )
    .unwrap();
    let (atts, links) = attachments_of("slack.acme:C1:1712345678.123456", &files);
    assert!(atts.is_empty());
    assert_eq!(links, ["Plan", "Slack document"]);
}

#[tokio::test]
async fn an_aborted_fetch_leaves_no_temporary_file() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    // Half of the file, then nothing more.
    let _server = AbortOnDrop(tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        let whole = typed(200, "text/plain", "hello world");
        let (first, _) = whole.split_at(whole.len() - 5);
        socket.write_all(first.as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    }));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    let fetch = {
        let (api, path) = (api(&format!("{base}api/")), path.clone());
        let url = format!("{base}files/f1/a.txt");
        tokio::spawn(async move { api.download(&url, &path, Duration::from_secs(60)).await })
    };
    let names = || -> Vec<String> {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while !names()
            .iter()
            .any(|n| Path::new(n).extension().is_some_and(|e| e == "tmp"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the fetch writes its temporary file");
    fetch.abort();
    assert!(fetch.await.unwrap_err().is_cancelled());
    assert!(names().is_empty(), "{:?}", names());
}

#[tokio::test]
async fn a_live_fetch_in_flight_stops_with_the_session() {
    // A server that holds the file until `go`, and answers everything else with an error.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let (go, release) = tokio::sync::watch::channel(false);
    let (arrived, mut fetching) = mpsc::unbounded_channel();
    let _server = AbortOnDrop(tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (mut release, arrived) = (release.clone(), arrived.clone());
            tokio::spawn(async move {
                let request = read_request(&mut socket).await;
                let reply = if request.starts_with("get /files/") {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the test can stop waiting for the arrival, and then nobody reads it"
                    )]
                    let _ = arrived.send(());
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the test drops the release sender at its end, and then the fake server answers at once"
                    )]
                    let _ = release.wait_for(|go| *go).await;
                    typed(200, "application/pdf", "pdf")
                } else {
                    answer(200, &[], r#"{"ok":false,"error":"no_canned_answer"}"#)
                };
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the client can close the connection first, and the test checks the client side only"
                )]
                let _ = socket.write_all(reply.as_bytes()).await;
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the client can close the connection first, and the test checks the client side only"
                )]
                let _ = socket.shutdown().await;
            });
        }
    }));
    let (ctx, mut rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: String::new(),
        credentials: BOTH_TOKENS,
    };
    let state = State::new(ctx, api(&format!("{base}api/")), adapter, own_file()).into_shared();
    state.known.lock().unwrap().insert("C1".to_owned());
    state
        .file
        .lock()
        .unwrap()
        .conversations
        .insert("C1".to_owned(), Progress::default());
    follow(&state, &["C1"]);
    let json = r#"{"type":"message","subtype":"file_share","channel":"C1","user":"U1","text":"",
        "ts":"1712345900.000100","files":[{"id":"F3","name":"report.pdf",
        "mimetype":"application/pdf","size":3,"url_private_download":"BASEfiles/f3/report.pdf"}]}"#
        .replace("BASE", &base);
    state.on_event(event(&json)).await;
    tokio::time::timeout(Duration::from_secs(5), fetching.recv())
        .await
        .expect("the fetch is in flight");

    let (tx, mut cmds) = mpsc::channel(1);
    tx.send(Command::Shutdown).await.unwrap();
    assert!(matches!(session(&state, &mut cmds).await, Ended::Shutdown));
    go.send(true).unwrap();
    // Every task of the session lets go of the state, the fetch too.
    tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&state) > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the fetch stopped");
    let messages = drain_events(&mut rx)
        .into_iter()
        .filter(|e| matches!(e, Event::Message(_)))
        .count();
    assert_eq!(
        messages, 1,
        "the pointer only, no fetched file after the shutdown"
    );
}

#[tokio::test]
async fn a_live_edit_that_adds_a_file_fetches_it() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    let json = r#"{"type":"message","subtype":"message_changed","channel":"C1",
        "ts":"1712345901.000000","message":{"user":"U1","text":"see this",
        "ts":"1712345900.000100","edited":{"user":"U1","ts":"1712345901.000000"},
        "files":[{"id":"F4","name":"notes.txt","mimetype":"text/plain","size":3,
        "url_private_download":"BASEfiles/f4/notes.txt"}]}}"#
        .replace("BASE", &routes.base);
    routes.on("/files/f4/notes.txt", typed(200, "text/plain", "txt"));
    let page: Vec<MessageJson> = vec![serde_json::from_str(&json).unwrap()];
    state
        .emit_page("C1", &page, Priority::User, Media::Live)
        .await;
    let events = drain_events(&mut rx);
    let [msg] = &messages(&events)[..] else {
        panic!("{events:?}");
    };
    let path = msg.attachments[0].local_path.as_ref().expect("fetched");
    assert_eq!(std::fs::read(path).unwrap(), b"txt");
}

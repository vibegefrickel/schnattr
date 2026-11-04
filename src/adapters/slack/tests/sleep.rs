//! Socket Mode after a sleep of the Mac: drops and failed connects told apart.

use super::*;

#[test]
fn a_wall_clock_jump_past_the_monotonic_clock_means_the_mac_slept() {
    let secs = Duration::from_secs;
    assert!(slept(secs(990), secs(5)), "a DarkWake after 16 minutes");
    assert!(slept(secs(36), secs(5)));
    assert!(!slept(secs(35), secs(5)), "30 s at most is clock noise");
    assert!(!slept(secs(30), secs(30)), "both clocks ran: awake");
    assert!(
        !slept(secs(0), secs(90)),
        "a wall clock set back is no sleep"
    );
}

#[tokio::test(start_paused = true)]
async fn a_drop_after_a_sleep_of_the_mac_is_told_apart() {
    let (queue, _events) = mpsc::channel(8);
    for frame_after_wake in [false, true] {
        let link = Arc::new(FakeLink::default());
        let (socket, remote) = fake_socket();
        let mac = Arc::clone(&link);
        let wake = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            mac.sleep(Duration::from_secs(990));
            if frame_after_wake {
                remote
                    .frames
                    .send(Ok(Frame::Pong(reqwest_websocket::Bytes::new())))
                    .unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            drop(remote);
        });
        let end = serve_socket(&*link, socket, &mut Inbox::default(), &queue).await;
        wake.await.unwrap();
        assert!(
            matches!(&end, SocketEnd::Lost { slept, .. } if *slept != frame_after_wake),
            "a frame after the wake shows that the connection lived on"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_drop_after_a_sleep_is_no_failure_and_reconnects_at_once() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = live_state(&routes, &[]);
    let young = Duration::from_secs(5);
    let mut failures = 2;
    let start = tokio::time::Instant::now();
    state.after_lost("reset", true, young, &mut failures).await;
    assert_eq!((failures, start.elapsed()), (0, Duration::ZERO));
    state.after_lost("reset", false, young, &mut failures).await;
    assert_eq!((failures, start.elapsed()), (1, Duration::from_secs(5)));
}

/// A real connection error: `apps.connections.open` gives a URL at the discard port.
async fn connection_error() -> anyhow::Error {
    let routes = Routes::start().await;
    routes.ok(
        "apps.connections.open",
        r#"{"ok":true,"url":"ws://127.0.0.1:9/link/?ticket=t"}"#,
    );
    let api = routes.api();
    let Err(e) = socket::Slack(&api).connect().await else {
        panic!("connected to the discard port");
    };
    assert!(is_connection_error(&e), "{e:#}");
    e
}

/// The log lines at `debug` and above, for the thread of the test, while the guard lives.
fn capture_logs() -> (tracing::subscriber::DefaultGuard, LogSink) {
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .finish();
    (tracing::subscriber::set_default(subscriber), sink)
}

#[derive(Clone, Default)]
struct LogSink(Arc<StdMutex<Vec<u8>>>);

impl LogSink {
    /// The lines with `needle` since the last call; the sink is empty after it.
    fn take(&self, needle: &str) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter(|line| line.contains(needle))
            .map(str::to_owned)
            .collect()
    }
}

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_connect_failure_after_a_sleep_is_told_apart() {
    let reset = connection_error().await;
    // Virtual time from here: the hello timeout comes at once.
    tokio::time::pause();
    let (silent, _remote) = fake_socket();
    let Err(no_hello) = open(&FakeLink::with(vec![Ok(silent)])).await else {
        panic!("a hello from a silent socket");
    };
    let refused = error_of("internal_error", "slack.acme");
    let link = FakeLink::default();
    let mac_slept = || link.sleep(Duration::from_secs(990));

    let mut wake = Wake::new(true, link.wall_clock());
    assert!(
        wake.explains(&reset, link.wall_clock()),
        "the first failure after a drop in the sleep"
    );
    mac_slept();
    assert!(
        wake.explains(&no_hello, link.wall_clock()),
        "the first retry: the Mac slept during the backoff or the attempt"
    );
    mac_slept();
    assert!(
        !wake.explains(&reset, link.wall_clock()),
        "after the first retry, a failure is real: an outage with the lid closed stays visible"
    );

    let mut wake = Wake::new(true, link.wall_clock());
    assert!(wake.explains(&reset, link.wall_clock()));
    assert!(
        !wake.explains(&reset, link.wall_clock()),
        "the retry fails too without a new sleep: an outage"
    );
    let mut wake = Wake::new(true, link.wall_clock());
    assert!(
        !wake.explains(&refused, link.wall_clock()),
        "Slack answered: no connection error"
    );

    let mut awake = Wake::new(false, link.wall_clock());
    assert!(
        !awake.explains(&reset, link.wall_clock()),
        "no sleep: a real failure"
    );
    link.sleep(Duration::from_secs(20));
    assert!(
        !awake.explains(&no_hello, link.wall_clock()),
        "20 s is clock noise, no sleep"
    );
}

#[tokio::test]
async fn the_live_loop_logs_a_connect_failure_after_a_sleep_at_debug() {
    let errors = [connection_error().await, connection_error().await];
    tokio::time::pause();
    let routes = Routes::start().await;
    let (_guard, logs) = capture_logs();
    for (mac_slept, reset) in [true, false].into_iter().zip(errors) {
        let (state, mut rx, _dir) = live_state(&routes, &[]);
        let (first, first_remote) = fake_socket();
        first_remote.push(HELLO);
        let (second, second_remote) = fake_socket();
        second_remote.push(HELLO);
        let link = FakeLink::with(vec![Ok(first), Err(reset), Ok(second)]);
        let watch = async {
            events_until(&mut rx, |e| count_connected(e) == 1).await;
            if mac_slept {
                link.sleep(Duration::from_secs(990));
            }
            drop(first_remote);
            events_until(&mut rx, |e| count_connected(e) == 1).await;
        };
        tokio::select! {
            _ = state.live(&link) => panic!("the live loop ended"),
            () = watch => {}
        }
        let lines = logs.take("Retrying in");
        let [line] = &lines[..] else {
            panic!("not one failed attempt: {lines:?}");
        };
        if mac_slept {
            assert!(
                line.contains("DEBUG") && line.ends_with("Retrying in 5s (the Mac woke)"),
                "the drop in the sleep starts the backoff over: {line}"
            );
        } else {
            assert!(
                line.contains("WARN") && line.ends_with("Retrying in 15s"),
                "a young drop counts as a failure: {line}"
            );
        }
        drop(second_remote);
    }
}

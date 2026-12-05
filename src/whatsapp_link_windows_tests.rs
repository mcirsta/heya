use super::*;
use std::sync::mpsc;

fn unique(test: &str) -> HSTRING {
    HSTRING::from(format!(
        r"\\.\pipe\org.heya.Heya.test.{}.{test}",
        std::process::id()
    ))
}

#[test]
fn messages_round_trip_and_malformed_ones_are_refused() {
    assert_eq!(parse(&message(None)), Ok(None));
    let link = "https://wa.me/15551234567?text=h%C3%A9";
    assert_eq!(parse(&message(Some(link))), Ok(Some(link.to_owned())));
    for bad in [&b""[..], b"O", b"X", b"A1", b"O\xff"] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn later_launches_forward_to_the_first_until_it_stops() {
    let name = unique("forward");
    let (sender, received) = mpsc::channel();
    let accept = Arc::new(AtomicBool::new(true));
    let open = accept.clone();
    let Start::Primary(Some(service)) = start_named(name.clone(), None, move |link| {
        open.load(Ordering::Acquire) && sender.send(link).is_ok()
    }) else {
        panic!("the first launch serves");
    };
    let refuse = |_| -> bool { panic!("a forwarding launch never serves") };
    assert!(matches!(
        start_named(name.clone(), None, refuse),
        Start::Forwarded
    ));
    assert_eq!(received.recv_timeout(IO_TIMEOUT).unwrap(), None);
    let link = "https://wa.me/15551234567";
    assert!(matches!(
        start_named(name.clone(), Some(link), refuse),
        Start::Forwarded
    ));
    assert_eq!(
        received.recv_timeout(IO_TIMEOUT).unwrap().as_deref(),
        Some(link)
    );
    // A busy window refuses; an oversized link is refused unread.
    accept.store(false, Ordering::Release);
    assert!(matches!(
        start_named(name.clone(), None, refuse),
        Start::Rejected
    ));
    accept.store(true, Ordering::Release);
    let long = "x".repeat(MAX_MESSAGE);
    assert!(matches!(
        start_named(name.clone(), Some(&long), refuse),
        Start::Rejected
    ));
    assert!(received.try_recv().is_err());
    // Stopping removes the pipe promptly, so the next launch serves.
    let began = Instant::now();
    drop(service);
    assert!(began.elapsed() < Duration::from_secs(1));
    let Start::Primary(Some(_next)) = start_named(name, None, |_| true) else {
        panic!("a launch after the first closed serves");
    };
}

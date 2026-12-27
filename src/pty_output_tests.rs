use super::*;

#[test]
fn pty_stream_bounds_inflight_output_until_the_last_message_clone_drops() {
    use iced::futures::{FutureExt, Stream, StreamExt};
    use jterm_core::exit_status::ExitTail;
    use jterm_core::output_batch::OutputSource;

    // Poll without a timeout or a live executor. The channel may poll its
    // receiver before driving its producer on the first turn.
    fn poll(stream: &mut (impl Stream<Item = Message> + Unpin)) -> Option<Option<Message>> {
        (0..4).find_map(|_| stream.next().now_or_never())
    }
    let (sender, events) = crossbeam_channel::unbounded();
    let wake = Arc::new(tokio::sync::Notify::new());
    let key = PtySubscriptionKey {
        id: 21,
        master_fd: 67,
        events: events.clone(),
        wake: Arc::clone(&wake),
    };
    let mut stream = std::pin::pin!(pty_stream(key));
    assert!(poll(&mut stream).is_none());
    let mut source = OutputSource::default();
    let start = std::time::Instant::now();
    for n in 0..=PTY_OUTPUT_IN_FLIGHT {
        let time = start + std::time::Duration::from_millis(n as u64);
        sender
            .send(SessionEvent::Output(source.batch(vec![n as u8], time)))
            .unwrap();
    }
    wake.notify_one();
    let mut held = Vec::new();
    for n in 0..PTY_OUTPUT_IN_FLIGHT {
        let msg = poll(&mut stream).unwrap().unwrap();
        let Message::PtyOutput(21, 67, data, Some(stamp)) = &msg else {
            panic!("unexpected message");
        };
        assert_eq!(data[..], [n as u8]);
        assert_eq!(Some(stamp.epoch), source.epoch());
        assert_eq!(stamp.seq, n as u64 + 1);
        assert_eq!(
            stamp.read_at,
            start + std::time::Duration::from_millis(n as u64)
        );
        held.push(msg);
    }
    let duplicate = held[0].clone();
    drop(held.remove(0));
    assert!(poll(&mut stream).is_none());
    assert_eq!(events.len(), 1, "leave backpressure on the actor");
    drop(duplicate);
    let Some(Some(Message::PtyOutput(21, 67, last, _))) = poll(&mut stream) else {
        panic!("last batch must not require another wake");
    };
    assert_eq!(last[..], [PTY_OUTPUT_IN_FLIGHT as u8]);
    sender
        .send(SessionEvent::ExitTail(ExitTail::LimitReached))
        .unwrap();
    sender.send(SessionEvent::Exit(7)).unwrap();
    wake.notify_one();
    assert!(poll(&mut stream).is_none());
    drop(last);
    assert!(matches!(
        poll(&mut stream),
        Some(Some(Message::PtyExitTail(21, 67, ExitTail::LimitReached)))
    ));
    assert!(matches!(
        poll(&mut stream),
        Some(Some(Message::PtyExited(21, 67, 7)))
    ));
    assert!(matches!(poll(&mut stream), Some(None)));
}

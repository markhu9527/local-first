use super::*;

#[tokio::test]
async fn short_reads_stop_at_size() {
    let mut data = vec![42; 65_539];
    data.push(255);
    let (pause, reached, release) = gate();
    let (item, reads) = source(io::Cursor::new(data), 65_539, Some(pause));
    let mut src = ItemSource::new(7, item);
    let mut lengths = Vec::new();
    tokio::join!(
        async {
            while let Some((mut frame, n)) = src.next_frame().await.unwrap() {
                let mut wire = Vec::new();
                frame.write_to(&mut wire).await.unwrap();
                assert_eq!(&wire[4..], data_body(7, &vec![42; n]));
                lengths.push(n);
            }
        },
        async {
            reached.await.unwrap();
            assert_eq!(reads.bytes.load(Ordering::SeqCst), 0);
            release.send(()).unwrap();
        }
    );
    assert_eq!(lengths, [65_536, 3]);
    assert!(src.next_frame().await.unwrap().is_none());
    assert_eq!(reads.bytes.load(Ordering::SeqCst), 65_539);

    let (item, reads) = source(io::repeat(9), u64::MAX, None);
    let mut src = ItemSource::new(7, item);
    assert_eq!(src.next_frame().await.unwrap().unwrap().1, 65_536);
    assert_eq!(reads.bytes.load(Ordering::SeqCst), 65_536);
}

#[tokio::test]
async fn early_eof_is_local_storage() {
    let (item, reads) = source(&b"abcd"[..], 5, None);
    let mut src = ItemSource::new(7, item);
    let Err(err) = src.next_frame().await else {
        panic!("不足首块时不能交付数据帧或正常结束")
    };
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(reads.bytes.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn validate_before_write() {
    for bad in [data_body(7, b"def"), data_body(8, b"de")] {
        let (item, counts) = sink(7, None, VecDeque::new());
        let mut dest = ItemSink::new(item, 5);
        assert_eq!(dest.write_frame(&data_body(7, b"abc")).await.unwrap(), 3);
        assert!(matches!(
            dest.write_frame(&bad).await,
            Err(Failure::Protocol)
        ));
        assert_eq!(dest.remaining(), 2);
        drop(dest);
        let writes = counts.lock().unwrap();
        assert_eq!(writes.written, 3);
        assert!(writes.published.is_empty());
        assert_eq!(writes.discarded, 1);
    }
}

#[tokio::test]
async fn finish_requires_all_bytes() {
    let (item, counts) = sink(7, None, VecDeque::new());
    assert!(matches!(
        ItemSink::new(item, 1).finish().await,
        Err(Failure::Protocol)
    ));
    assert_eq!(counts.lock().unwrap().discarded, 1);

    let input = vec![19; 65_537];
    let (item, counts) = sink(7, None, VecDeque::new());
    let mut dest = ItemSink::new(item, input.len() as u64);
    assert_eq!(
        dest.write_frame(&data_body(7, &input)).await.unwrap(),
        input.len()
    );
    assert_eq!(dest.remaining(), 0);
    assert!(counts.lock().unwrap().published.is_empty());
    dest.finish().await.unwrap();
    assert_eq!(counts.lock().unwrap().published, input);
    assert_eq!(counts.lock().unwrap().ends, ["flush", "shutdown"]);

    for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
        let (item, counts) = sink(7, Some(stage), VecDeque::new());
        let mut dest = ItemSink::new(item, 3);
        let result = async {
            dest.write_frame(&data_body(7, b"abc")).await?;
            dest.finish().await
        }
        .await;
        assert!(
            matches!(result, Err(Failure::Storage(e)) if e.to_string() == format!("{stage:?}"))
        );
        let writes = counts.lock().unwrap();
        assert_eq!(writes.discarded, 1);
        assert!(writes.published.is_empty());
    }
}

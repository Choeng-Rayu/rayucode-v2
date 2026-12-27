use super::*;
use futures::{SinkExt, StreamExt};
use tokio::io::DuplexStream;
use tokio_tungstenite::tungstenite::Message;

type Side = (
    Reader<tokio::io::ReadHalf<DuplexStream>>,
    Writer<tokio::io::WriteHalf<DuplexStream>>,
);

fn ours(stream: DuplexStream, ahead: Vec<u8>) -> Side {
    let traffic = Arc::new(Traffic::default());
    let (read, write) = tokio::io::split(stream);
    (
        Reader::new(read, ahead, Arc::clone(&traffic)),
        Writer::new(write, traffic),
    )
}

/// Somebody who says exactly these bytes and then waits.
fn says(bytes: &[u8]) -> (Side, DuplexStream) {
    let (other, stream) = tokio::io::duplex(1 << 20);
    (ours(stream, bytes.to_vec()), other)
}

fn frame(first: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [7, 11, 13, 17];
    let mut out = vec![first, 0x80 | payload.len() as u8];
    out.extend_from_slice(&mask);
    out.extend(payload.iter().zip(mask.iter().cycle()).map(|(a, b)| a ^ b));
    out
}

#[tokio::test]
async fn another_library_understands_every_length() {
    let (client, server) = tokio::io::duplex(PIECE);
    let server = tokio::spawn(async move {
        let (stream, ahead) = accept(server).await.unwrap().unwrap();
        let (mut reader, mut writer) = ours(stream, ahead);
        loop {
            match reader.next(3 * PIECE).await.unwrap() {
                Frame::Text(text) => {
                    let counted = AtomicU64::new(0);
                    let text = String::from_utf8(text).unwrap();
                    let count = |n| {
                        counted.fetch_add(n as u64, Ordering::Relaxed);
                    };
                    writer.text(&text, count).await.unwrap();
                    assert_eq!(counted.into_inner(), text.len() as u64);
                }
                Frame::Ping(payload) => writer.pong(&payload).await.unwrap(),
                Frame::Pong => writer.close(4001, "removed").await.unwrap(),
                Frame::Close => return,
            }
        }
    });
    let (mut client, _) = tokio_tungstenite::client_async("ws://computer/", client)
        .await
        .unwrap();
    for length in [0, 1, 125, 126, 127, 65_535, 65_536, PIECE + 1, 3 * PIECE] {
        let text = "é".repeat(length / 2) + if length % 2 == 1 { "x" } else { "" };
        client.send(Message::Text(text.clone())).await.unwrap();
        assert_eq!(client.next().await.unwrap().unwrap(), Message::Text(text));
    }
    client.send(Message::Ping(vec![1, 2, 3])).await.unwrap();
    assert_eq!(
        client.next().await.unwrap().unwrap(),
        Message::Pong(vec![1, 2, 3])
    );
    client.send(Message::Pong(vec![])).await.unwrap();
    let Message::Close(Some(close)) = client.next().await.unwrap().unwrap() else {
        panic!("not a close");
    };
    assert_eq!((u16::from(close.code), &*close.reason), (4001, "removed"));
    assert!(client.next().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn a_message_in_parts_with_a_ping_in_between() {
    let mut bytes = frame(0x01, b"one ");
    bytes.extend(frame(0x89, b"there?"));
    bytes.extend(frame(0x00, b""));
    bytes.extend(frame(0x80, b"two"));
    bytes.extend(frame(0x81, b"three"));
    // It does not matter how it is cut into pieces.
    for piece in [1, 2, 7, 1000] {
        let ((mut reader, _writer), mut other) = says(&[]);
        let bytes = bytes.clone();
        let sending = tokio::spawn(async move {
            for piece in bytes.chunks(piece) {
                other.write_all(piece).await.unwrap();
                tokio::task::yield_now().await;
            }
            other
        });
        assert_eq!(reader.next(8).await.unwrap(), Frame::Ping(b"there?".into()));
        assert_eq!(
            reader.next(8).await.unwrap(),
            Frame::Text(b"one two".into())
        );
        assert_eq!(reader.next(8).await.unwrap(), Frame::Text(b"three".into()));
        drop(sending.await.unwrap());
        assert!(reader.next(8).await.is_err());
    }
}

#[tokio::test]
async fn nothing_is_lost_when_reading_is_interrupted() {
    let ((mut reader, _writer), mut other) = says(&[]);
    for byte in frame(0x81, b"slowly") {
        let soon = std::time::Duration::from_millis(1);
        assert!(
            tokio::time::timeout(soon, reader.next(100)).await.is_err(),
            "it is not complete"
        );
        other.write_all(&[byte]).await.unwrap();
    }
    assert_eq!(
        reader.next(100).await.unwrap(),
        Frame::Text(b"slowly".into())
    );
}

#[tokio::test]
async fn what_is_wrong_ends_the_connection() {
    let mut without_mask = frame(0x81, b"hello");
    without_mask[1] &= 0x7f;
    for (what, bytes) in [
        ("not masked", without_mask),
        ("binary", frame(0x82, b"x")),
        ("a flag of an extension", frame(0xc1, b"x")),
        ("a kind that nobody knows", frame(0x83, b"x")),
        ("a rest without a beginning", frame(0x80, b"x")),
        ("a ping in parts", frame(0x09, b"x")),
        ("too long", frame(0x81, &[b'x'; 101])),
        ("a ping that is too long", {
            let mut bytes = vec![0x89, 0xfe, 0, 126, 0, 0, 0, 0];
            bytes.extend([0; 126]);
            bytes
        }),
        ("a second beginning", {
            let mut bytes = frame(0x01, b"a");
            bytes.extend(frame(0x81, b"b"));
            bytes
        }),
        ("too long in parts", {
            let mut bytes = frame(0x01, &[b'x'; 60]);
            bytes.extend(frame(0x80, &[b'x'; 41]));
            bytes
        }),
        ("as long as numbers go", {
            let mut bytes = vec![0x81, 0xff];
            bytes.extend([0xff; 12]);
            bytes
        }),
    ] {
        let ((mut reader, _writer), _other) = says(&bytes);
        assert!(reader.next(100).await.is_err(), "{what}");
    }
}

#[tokio::test]
async fn a_long_message_that_is_only_announced_takes_no_memory() {
    let mut bytes = vec![0x81, 0xff];
    bytes.extend((30_u64 << 20).to_be_bytes());
    bytes.extend([0; 4]);
    bytes.extend([b'x'; 10]);
    let ((mut reader, _writer), other) = says(&bytes);
    drop(other);
    assert!(reader.next(32 << 20).await.is_err());
    assert!(reader.message.capacity() <= 2 * PIECE);
}

#[tokio::test]
async fn random_bytes_do_no_harm() {
    // A small generator, so that a failure can be repeated.
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..3000 {
        let length = next() as usize % 80;
        let bytes: Vec<u8> = (0..length)
            .map(|i| match (i, next()) {
                // Often something that looks like a frame.
                (0, n) => [0x81, 0x01, 0x80, 0x89, 0x88, n as u8][n as usize % 6],
                (1, n) if n % 4 > 0 => 0x80 | ((n >> 8) as u8 % 128),
                (_, n) => n as u8,
            })
            .collect();
        let ((mut reader, _writer), other) = says(&bytes);
        drop(other);
        while reader.next(64).await.is_ok() {}
        let (mut client, server) = tokio::io::duplex(1024);
        client.write_all(&bytes).await.unwrap();
        client.shutdown().await.unwrap();
        assert!(accept(server).await.is_err(), "{bytes:?}");
    }
}

#[tokio::test]
async fn a_browser_gets_a_sentence_and_a_flood_an_end() {
    let ask = async |request: String| {
        let (mut client, server) = tokio::io::duplex(1 << 16);
        client.write_all(request.as_bytes()).await.unwrap();
        let result = accept(server).await;
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        (result.map(|accepted| accepted.is_some()), answer)
    };
    let (accepted, answer) = ask("GET / HTTP/1.1\r\nHost: 192.168.0.7\r\n\r\n".into()).await;
    assert!(matches!(accepted, Ok(false)));
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with(PLAIN_ANSWER));
    // A WebSocket of a version that does not exist, and one without a key.
    for lines in [
        "Upgrade: websocket\r\nSec-WebSocket-Key: a\r\nSec-WebSocket-Version: 7",
        "Upgrade: websocket\r\nSec-WebSocket-Version: 13",
        "Upgrade: h2c\r\nSec-WebSocket-Key: a\r\nSec-WebSocket-Version: 13",
    ] {
        let (accepted, _) = ask(format!("GET / HTTP/1.1\r\n{lines}\r\n\r\n")).await;
        assert!(matches!(accepted, Ok(false)), "{lines}");
    }
    let endless = format!("GET / HTTP/1.1\r\nX: {}", "a".repeat(3 * SMALL));
    assert!(ask(endless).await.0.is_err());
    assert!(ask("POST ".repeat(100)).await.0.is_err());
}

#[tokio::test]
async fn what_comes_right_behind_the_request_is_kept() {
    let (mut client, server) = tokio::io::duplex(1 << 16);
    let mut bytes = b"GET /x HTTP/1.1\r\nHost: a\r\nConnection: Upgrade\r\nupgrade: WebSocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n".to_vec();
    bytes.extend(frame(0x81, b"early"));
    client.write_all(&bytes).await.unwrap();
    let (stream, ahead) = accept(server).await.unwrap().unwrap();
    let (mut reader, _writer) = ours(stream, ahead);
    assert_eq!(
        reader.next(SMALL).await.unwrap(),
        Frame::Text(b"early".into())
    );
    let mut answer = vec![0; 200];
    let length = client.read(&mut answer).await.unwrap();
    let answer = String::from_utf8_lossy(&answer[..length]).into_owned();
    // The example of RFC 6455.
    assert!(answer.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
}

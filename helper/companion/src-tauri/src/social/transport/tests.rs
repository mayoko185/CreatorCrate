use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::*;
use crate::social::mock_server::{MockServer, TOKEN, response};

const SHORT: Duration = Duration::from_millis(400);
const LONG: Duration = Duration::from_secs(20);

fn server(mock: &MockServer) -> Server {
    Server::look_up(&mock.origin(), &system_lookup).unwrap()
}

fn get(path: &str) -> Call<'_> {
    Call {
        method: Method::Get,
        path,
        bearer: None,
        json: None,
        limit: LONG,
    }
}

fn read(mock: &MockServer, limit: usize) -> Result<Vec<u8>, BodyError> {
    let answer = server(mock).send(&get("/a"), &Cancellation::default());
    answer.map_err(BodyError::Failed)?.read(limit)
}

/// A server that sends these bytes and closes the connection.
fn sending(data: impl Into<Vec<u8>>) -> MockServer {
    let data = data.into();
    MockServer::new(move |_, connection| {
        let _ = connection.write_all(&data);
    })
}

#[test]
fn a_request_carries_its_token_and_nothing_about_the_user() {
    let mock = MockServer::new(|_, connection| {
        let _ = connection.write_all(&response(200, "Set-Cookie: session=1; Path=/\r\n", b"{}"));
    });
    let server = server(&mock);
    let token = Secret::parse(TOKEN).unwrap();
    for _ in 0..2 {
        let call = Call {
            method: Method::Patch,
            bearer: Some(&token),
            json: Some(r#"{"ä":1}"#),
            ..get("/social-prep/x")
        };
        let answer = server.send(&call, &Cancellation::default()).unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.read(10).unwrap(), b"{}");
    }
    let received = mock.received();
    assert_eq!(received.len(), 2);
    let version = env!("CARGO_PKG_VERSION");
    let expected = format!(
        "PATCH /social-prep/x HTTP/1.1\r\nHost: {}\r\nUser-Agent: CreatorCrate-Companion/{version}\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 8",
        mock.address()
    );
    // The second one is the same: the cookie wasn't kept.
    for request in received {
        assert_eq!(request.head, expected);
        assert_eq!(request.body, r#"{"ä":1}"#);
    }
}

#[test]
fn redirects_are_refused_and_never_followed() {
    let elsewhere = sending(response(200, "", b"{}"));
    for status in [301, 302, 303, 307, 308] {
        let target = format!("Location: http://{}/stolen\r\n", elsewhere.address());
        let mock = sending(response(status, &target, b""));
        let token = Secret::parse(TOKEN).unwrap();
        let call = Call {
            bearer: Some(&token),
            ..get("/a")
        };
        let answer = server(&mock).send(&call, &Cancellation::default());
        assert_eq!(answer.err(), Some(Failure::RedirectRefused), "{status}");
        assert_eq!(mock.received().len(), 1);
    }
    assert!(elsewhere.received().is_empty());
}

#[test]
fn a_name_that_leads_elsewhere_later_changes_nothing() {
    let first = sending(response(200, "", b"first"));
    let second = sending(response(200, "", b"second"));
    let addresses = [first.address(), second.address()];
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let port = first.address().port();
    let lookup = move |host: &str, wanted: u16| {
        assert_eq!((host, wanted), ("cc.test", port));
        // The attacker's name server answers differently from the second time on.
        let index = count.fetch_add(1, Ordering::Relaxed).min(1);
        Ok(vec![SocketAddr::new(addresses[index].ip(), port)])
    };
    let origin = InstallOrigin::parse(&format!("http://cc.test:{port}")).unwrap();
    let server = Server::look_up(&origin, &lookup).unwrap();
    for _ in 0..3 {
        let answer = server.send(&get("/a"), &Cancellation::default()).unwrap();
        assert_eq!(answer.read(10).unwrap(), b"first");
    }
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    assert!(second.received().is_empty());
    // The server still learns the name it was asked for.
    let host = format!("cc.test:{port}");
    assert!(first.received().iter().all(|it| it.field("host") == Some(&host)));
}

#[test]
fn only_safe_addresses_are_accepted() {
    let look_up = |origin: &str, addresses: &[&str]| {
        let origin = InstallOrigin::parse(origin).unwrap();
        let port = origin.url().port_or_known_default().unwrap();
        let addresses: Vec<SocketAddr> = addresses
            .iter()
            .map(|it| SocketAddr::new(it.parse().unwrap(), port))
            .collect();
        let found = Server::look_up(&origin, &move |_: &str, _: u16| Ok(addresses.clone()));
        found.map(|server| server.addresses.len())
    };
    let plain = "http://cc.test";
    for local in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "172.31.255.1", "192.168.1.20", "::1", "fd00::1"] {
        assert_eq!(look_up(plain, &[local]), Ok(1), "{local}");
    }
    for public in [
        "8.8.8.8", "172.32.0.1", "169.254.169.254", "100.64.0.1", "2001:db8::1", "fe80::1",
        "::ffff:10.0.0.1",
    ] {
        assert_eq!(look_up(plain, &[public]), Err(Failure::InsecureServer), "{public}");
        assert_eq!(look_up(plain, &["10.0.0.1", public]), Err(Failure::InsecureServer));
        assert_eq!(look_up("https://cc.test", &[public]), Ok(1), "{public}");
    }
    assert_eq!(look_up("http://8.8.8.8", &[]), Err(Failure::InsecureServer));
    assert_eq!(look_up("http://[::1]:3000", &[]), Ok(1));
    for origin in [plain, "https://cc.test"] {
        assert_eq!(look_up(origin, &[]), Err(Failure::Unreachable));
        for nowhere in ["0.0.0.0", "::", "224.0.0.1"] {
            assert_eq!(look_up(origin, &[nowhere]), Err(Failure::Unreachable), "{nowhere}");
        }
    }
    let failing = |_: &str, _: u16| Err(io::ErrorKind::NotFound.into());
    let origin = InstallOrigin::parse(plain).unwrap();
    assert_eq!(Server::look_up(&origin, &failing).err(), Some(Failure::Unreachable));
}

#[test]
fn every_way_to_mark_the_end_of_an_answer_works() {
    for (sent, expected) in [
        ("HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\n12345 and more", "12345"),
        ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n12345", "12345"),
        ("HTTP/1.1 200\r\nContent-Length: 0\r\n\r\n", ""),
        ("HTTP/1.0 200 OK\r\n\r\n12345", "12345"),
        ("HTTP/1.1 204 No Content\r\n\r\n", ""),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n3\r\n123\r\nA;x=y\r\n4567890abc\r\n0\r\nField: x\r\n\r\n",
            "1234567890abc",
        ),
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            "{}",
        ),
    ] {
        assert_eq!(read(&sending(sent), 100).unwrap(), expected.as_bytes(), "{sent}");
        // The same, one byte at a time.
        let slow = MockServer::new(move |_, connection| {
            let _ = connection.set_nodelay(true);
            for byte in sent.bytes() {
                let _ = connection.write_all(&[byte]);
                std::thread::yield_now();
            }
        });
        assert_eq!(read(&slow, 100).unwrap(), expected.as_bytes(), "{sent}");
    }
}

#[test]
fn contradictory_or_incomplete_answers_are_errors() {
    use Failure::{InvalidAnswer, Unreachable};
    let ok = "HTTP/1.1 200 OK\r\n";
    for (sent, expected) in [
        (String::new(), Unreachable),
        ("HTTP/1.1 200 OK\r\nContent-".into(), Unreachable),
        (format!("{ok}Content-Length: 5\r\n\r\n123"), Unreachable),
        (format!("{ok}Transfer-Encoding: chunked\r\n\r\n5\r\n123"), Unreachable),
        (format!("{ok}Transfer-Encoding: chunked\r\n\r\n3\r\n123\r\n"), Unreachable),
        ("SSH-2.0-OpenSSH\r\n\r\n".into(), InvalidAnswer),
        ("HTTP/2 200\r\n\r\n".into(), InvalidAnswer),
        ("HTTP/1.1 20 OK\r\n\r\n".into(), InvalidAnswer),
        ("HTTP/1.1 +20 OK\r\n\r\n".into(), InvalidAnswer),
        (format!("{ok}no colon\r\n\r\n"), InvalidAnswer),
        (format!("{ok}A: b\r\n folded: c\r\n\r\n"), InvalidAnswer),
        (format!("{ok}Content-Length : 5\r\n\r\n12345"), InvalidAnswer),
        (format!("{ok}Content-Length: +5\r\n\r\n12345"), InvalidAnswer),
        (format!("{ok}Content-Length: 5\r\nContent-Length: 6\r\n\r\n12345"), InvalidAnswer),
        (format!("{ok}Content-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n12345"), InvalidAnswer),
        (format!("{ok}Transfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n"), InvalidAnswer),
        (format!("{ok}Content-Encoding: gzip\r\nContent-Length: 0\r\n\r\n"), InvalidAnswer),
        (format!("{ok}Transfer-Encoding: chunked\r\n\r\nxyz\r\n"), InvalidAnswer),
        (format!("{ok}Transfer-Encoding: chunked\r\n\r\n3\r\n12345\r\n0\r\n\r\n"), InvalidAnswer),
        (format!("{ok}{}\r\n\r\n", "A: b\r\n".repeat(20_000)), InvalidAnswer),
    ] {
        let start = sent.chars().take(80).collect::<String>();
        assert_eq!(read(&sending(sent), 100), Err(BodyError::Failed(expected)), "{start}");
    }
}

#[test]
fn a_large_answer_is_given_up_as_soon_as_the_limit_is_known_to_be_exceeded() {
    // Announced: nothing of the body is waited for.
    let announced = sending("HTTP/1.1 200 OK\r\nContent-Length: 1001\r\n\r\n");
    assert_eq!(read(&announced, 1000), Err(BodyError::TooLarge));
    assert_eq!(read(&sending(response(200, "", &[b'x'; 1000])), 1000).unwrap().len(), 1000);

    // Not announced: the server would go on forever.
    for (start, piece) in [
        ("HTTP/1.1 200 OK\r\n\r\n", vec![b'x'; 65_536]),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            [b"10000\r\n".as_slice(), &[b'x'; 65_536], b"\r\n"].concat(),
        ),
    ] {
        let sent = Arc::new(AtomicU64::new(0));
        let count = sent.clone();
        let (finished, wait) = std::sync::mpsc::channel();
        let endless = MockServer::new(move |_, connection| {
            let _ = connection.write_all(start.as_bytes());
            while connection.write_all(&piece).is_ok() {
                count.fetch_add(piece.len() as u64, Ordering::Relaxed);
            }
            let _ = finished.send(());
        });
        let mut written = 0;
        let answer = server(&endless).send(&get("/a"), &Cancellation::default()).unwrap();
        let limit = 1_000_000;
        let result = answer.stream(limit, |piece| {
            written += piece.len() as u64;
            Ok(())
        });
        assert_eq!(result, Err(BodyError::TooLarge));
        assert!(written <= limit, "nothing beyond the limit is passed on");
        wait.recv_timeout(LONG).expect("the connection must be closed");
        // The rest is what the buffers of the system hold.
        assert!(sent.load(Ordering::Relaxed) < 50_000_000);
    }
}

#[test]
fn a_silent_server_is_given_up_after_the_limit() {
    let silent = MockServer::new(|_, connection| {
        let _ = connection.read(&mut [0]);
    });
    let trickling = MockServer::new(|_, connection| {
        while connection.write_all(b"H").is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    for mock in [silent, trickling] {
        let begun = Instant::now();
        let call = Call {
            limit: SHORT,
            ..get("/a")
        };
        let answer = server(&mock).send(&call, &Cancellation::default());
        assert_eq!(answer.err(), Some(Failure::Unreachable));
        assert!((SHORT..LONG / 2).contains(&begun.elapsed()));
    }
}

#[test]
fn cancelling_ends_a_request_at_once() {
    let before_head = MockServer::new(|_, connection| {
        let _ = connection.read(&mut [0]);
    });
    let in_body = MockServer::new(|_, connection| {
        let _ = connection.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n123");
        let _ = connection.read(&mut [0]);
    });
    // Whether the read has begun by then is a matter of luck, so this is repeated.
    for mock in [&before_head, &in_body].into_iter().cycle().take(12) {
        let cancellation = Cancellation::default();
        let other = cancellation.clone();
        let waiting = std::thread::spawn(move || {
            std::thread::sleep(SHORT / 4);
            other.cancel();
        });
        let begun = Instant::now();
        let answer = server(mock).send(&get("/a"), &cancellation);
        let result = answer.map_err(BodyError::Failed).and_then(|it| it.stream(100, |_| Ok(())));
        assert_eq!(result, Err(BodyError::Failed(Failure::Cancelled)));
        assert!(begun.elapsed() < LONG / 2);
        waiting.join().unwrap();
        assert!(cancellation.0.lock().unwrap().sockets.is_empty());
        let requests = mock.received().len();
        let again = server(mock).send(&get("/a"), &cancellation);
        assert_eq!(again.err(), Some(Failure::Cancelled));
        assert_eq!(mock.received().len(), requests);
    }
}

#[test]
fn an_encrypted_connection_never_falls_back_to_a_plain_one() {
    let mock = sending(response(200, "", b"{}"));
    let origin = InstallOrigin::parse(&format!("https://{}", mock.address())).unwrap();
    let server = Server::look_up(&origin, &system_lookup).unwrap();
    let token = Secret::parse(TOKEN).unwrap();
    let call = Call {
        bearer: Some(&token),
        limit: SHORT * 5,
        ..get("/a")
    };
    let answer = server.send(&call, &Cancellation::default());
    assert_eq!(answer.err(), Some(Failure::Unreachable));
    assert!(mock.received().is_empty(), "no request in plain text");
}

/// Needs a TLS server, which the standard library doesn't have. `COMPANION_TLS_TEST` is
/// `<port>,<file with its certificate in DER>`. It has to be valid for `localhost` only, and to
/// answer `/large` with 3,000,000 times `x` and everything else with `{}`.
#[test]
#[ignore = "needs the TLS server described above"]
fn encrypted_connections_work_and_are_verified() {
    let settings = std::env::var("COMPANION_TLS_TEST").unwrap();
    let (port, certificate) = settings.split_once(',').unwrap();
    let port: u16 = port.parse().unwrap();
    let certificate = std::fs::read(certificate).unwrap();
    let local = move |_: &str, port: u16| Ok(vec![SocketAddr::new([127, 0, 0, 1].into(), port)]);
    let look_up = |host: &str| {
        let origin = InstallOrigin::parse(&format!("https://{host}:{port}")).unwrap();
        Server::look_up(&origin, &local).unwrap()
    };
    let cancellation = Cancellation::default();

    // The system doesn't know the authority.
    let refused = look_up("localhost").send(&get("/a"), &cancellation);
    assert_eq!(refused.err(), Some(Failure::Certificate));

    // Refusals come first: GIO resumes TLS 1.3 sessions that it has verified before, and those
    // carry no certificate any more.
    let mut known = look_up("localhost");
    known.certificate = Some(b"another".to_vec());
    let refused = known.send(&get("/a"), &cancellation);
    assert_eq!(refused.err(), Some(Failure::Certificate));
    known.certificate = Some(certificate);
    let token = Secret::parse(TOKEN).unwrap();
    let call = Call {
        method: Method::Post,
        bearer: Some(&token),
        json: Some("{}"),
        ..get("/a")
    };
    assert_eq!(known.send(&call, &cancellation).unwrap().read(10).unwrap(), b"{}");
    let answer = known.send(&get("/large"), &cancellation).unwrap();
    let size = answer.stream(3_000_000, |piece| {
        assert!(piece.iter().all(|byte| *byte == b'x'));
        Ok(())
    });
    assert_eq!(size, Ok(3_000_000));
    let answer = known.send(&get("/large"), &cancellation).unwrap();
    assert_eq!(answer.stream(1_000_000, |_| Ok(())), Err(BodyError::TooLarge));
}

/// The part that a server on this computer can't show: a certificate that the system trusts is
/// accepted, but only for its own host. `COMPANION_TLS_PUBLIC` is the name of a public server.
#[test]
#[ignore = "connects to a public server"]
fn certificates_that_the_system_trusts_are_accepted_for_their_host_only() {
    let host = std::env::var("COMPANION_TLS_PUBLIC").unwrap();
    let origin = InstallOrigin::parse(&format!("https://{host}")).unwrap();
    let server = Server::look_up(&origin, &system_lookup).unwrap();
    let answer = server.send(&get("/"), &Cancellation::default()).unwrap();
    assert!(answer.is_success());
    assert!(!answer.read(1_000_000).unwrap().is_empty());

    let addresses = server.addresses.clone();
    let origin = InstallOrigin::parse("https://creatorcrate.test").unwrap();
    let other = Server::look_up(&origin, &move |_: &str, _: u16| Ok(addresses.clone())).unwrap();
    let refused = other.send(&get("/"), &Cancellation::default());
    assert!(matches!(refused.err(), Some(Failure::Certificate | Failure::Unreachable)));
}

#[test]
fn cancelling_while_a_request_begins_to_wait_ends_it_too() {
    let (sender, arrived) = std::sync::mpsc::channel();
    let mock = MockServer::new(move |_, connection| {
        sender.send(()).unwrap();
        // Until the other side gives up.
        let _ = connection.read(&mut [0]);
    });
    let server = server(&mock);
    for round in 0..150 {
        let cancellation = Cancellation::default();
        std::thread::scope(|scope| {
            let request = scope.spawn(|| server.send(&get("/x"), &cancellation).map(drop));
            arrived.recv().unwrap();
            // The wait for the answer starts about now, sometimes before this and sometimes after.
            for _ in 0..round * 20 {
                std::hint::spin_loop();
            }
            let begun = Instant::now();
            cancellation.cancel();
            assert!(begun.elapsed() < Duration::from_secs(1), "cancelling itself never waits");
            assert_eq!(request.join().unwrap(), Err(Failure::Cancelled));
            assert!(begun.elapsed() < Duration::from_secs(2), "round {round}: {:?}", begun.elapsed());
        });
    }
}

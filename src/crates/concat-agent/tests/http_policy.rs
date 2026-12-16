// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_agent::{Endpoint, Error, Flavour, ModelDiagnosticError, chat, diagnose_model, models};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::Duration,
};

fn serve(
    flavour: Flavour,
    status: &str,
    extra: &str,
    body: &str,
) -> (Endpoint, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut endpoint = Endpoint::custom(
        "local",
        format!("http://{}", listener.local_addr().unwrap()),
        "mock",
    );
    endpoint.flavour = flavour;
    endpoint.key = "fake-key".into();
    let response = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut body_len = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                body_len = length.trim().parse().unwrap();
            }
        }
        let mut request_body = vec![0; body_len];
        reader.read_exact(&mut request_body).unwrap();
        socket.write_all(response.as_bytes()).unwrap();
    });
    (endpoint, worker)
}

#[test]
fn generation_discards_http_and_stream_details_for_both_providers() {
    for flavour in [Flavour::OpenAi, Flavour::Anthropic] {
        let (endpoint, worker) = serve(
            flavour,
            "401 Unauthorized",
            "X-Provider: fake-header\r\n",
            "fake-key",
        );
        let error = chat(&endpoint, &[], &mut |_| panic!("unexpected output")).unwrap_err();
        assert!(matches!(error, Error::Status(401)));
        assert_eq!(error.to_string(), "model endpoint returned HTTP 401");
        assert_eq!(format!("{error:?}"), "Status(401)");
        worker.join().unwrap();

        let (endpoint, worker) = serve(
            flavour,
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            "data: {\"type\":\"error\",\"error\":{\"message\":\"fake-key\"}}\n\n",
        );
        let error = chat(&endpoint, &[], &mut |_| panic!("unexpected output")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "protocol: model endpoint reported a stream error"
        );
        worker.join().unwrap();
    }
}

#[test]
fn chat_picker_and_diagnostic_never_follow_redirects() {
    let destination = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    destination.set_nonblocking(true).unwrap();
    let location = format!(
        "Location: http://{}/forward\r\n",
        destination.local_addr().unwrap()
    );
    for flavour in [Flavour::OpenAi, Flavour::Anthropic] {
        for check in 0..3 {
            let (endpoint, worker) = serve(flavour, "302 Found", &location, "fake-key");
            match check {
                0 => assert!(matches!(
                    chat(&endpoint, &[], &mut |_| {}),
                    Err(Error::Status(302))
                )),
                1 => assert!(matches!(models(&endpoint), Err(Error::Status(302)))),
                _ => assert_eq!(
                    diagnose_model(&endpoint).unwrap_err(),
                    ModelDiagnosticError::Http(302)
                ),
            }
            worker.join().unwrap();
            assert_eq!(
                destination.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }
}

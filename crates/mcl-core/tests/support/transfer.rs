//! One loopback resource. Faults target the first range by offset, not arrival order.

use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub const DATA: &[u8] = b"0123456789abcdef";
pub const PREFIX: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    Interrupt,
    IgnoreResume,
    MalformedContentRange,
    Overlong,
    Truncated,
}

#[derive(Debug)]
pub struct Exchange {
    pub range: Option<String>,
    pub status: u16,
    pub body_bytes: usize,
}

#[derive(Debug, Default)]
pub struct Traffic {
    pub requests: Vec<Exchange>,
}

impl Traffic {
    pub fn range_requests(&self) -> usize {
        self.requests.iter().filter(|r| r.range.is_some()).count()
    }

    /// Body bytes written to the socket, including retries, excluding headers.
    pub fn bytes_sent(&self) -> usize {
        self.requests.iter().map(|r| r.body_bytes).sum()
    }
}

/// Drive the client and server together so failures propagate and no tasks outlive the test.
pub async fn observe<F: Future>(
    fault: Fault,
    client: impl FnOnce(SocketAddr) -> F,
) -> (F::Output, Traffic) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut traffic = Traffic::default();
    let server = async {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let exchange = respond(socket, fault, traffic.requests.is_empty()).await;
            traffic.requests.push(exchange);
        }
    };
    let result = tokio::select! {
        result = client(addr) => result,
        _ = server => unreachable!(),
        _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("{fault:?} timed out"),
    };
    (result, traffic)
}

async fn read_range(socket: &mut TcpStream) -> Option<String> {
    let mut lines = BufReader::new(socket).lines();
    assert_eq!(
        lines.next_line().await.unwrap().unwrap(),
        "GET /file HTTP/1.1"
    );
    let mut range = None;
    while let Some(line) = lines.next_line().await.unwrap() {
        if line.is_empty() {
            return range;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("range") {
            assert!(range.is_none(), "duplicate Range");
            range = Some(value.trim().to_owned());
        }
    }
    panic!("incomplete request headers")
}

async fn respond(mut socket: TcpStream, fault: Fault, first: bool) -> Exchange {
    let range = read_range(&mut socket).await;
    let total = DATA.len();
    let mut status = 200;
    let mut content_range = String::new();
    let mut length = total;
    let mut body = DATA;
    if first && matches!(fault, Fault::Interrupt | Fault::IgnoreResume) {
        assert!(range.is_none());
        body = &DATA[..PREFIX];
    } else if let Some(value) = range.as_deref().filter(|_| fault != Fault::IgnoreResume) {
        let (start, end) = value
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        let start: usize = start.parse().unwrap();
        let end = if end.is_empty() {
            total - 1
        } else {
            end.parse().unwrap()
        };
        status = 206;
        content_range = format!("Content-Range: bytes {start}-{end}/{total}\r\n");
        body = &DATA[start..=end];
        length = body.len();
        if start == 0 {
            match fault {
                Fault::MalformedContentRange => {
                    content_range = "Content-Range: bytes invalid\r\n".into()
                }
                Fault::Overlong => {
                    // Advertise the extra byte so the HTTP client delivers it.
                    body = &DATA[..=end + 1];
                    length = body.len();
                }
                Fault::Truncated => body = &body[..length - 1],
                _ => {}
            }
        }
    }
    let reason = if status == 206 {
        "Partial Content"
    } else {
        "OK"
    };
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\n{content_range}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    ).into_bytes();
    response.extend_from_slice(body);
    socket.write_all(&response).await.unwrap();
    Exchange {
        range,
        status,
        body_bytes: body.len(),
    }
}

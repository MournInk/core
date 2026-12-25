#[path = "support/transfer.rs"]
mod transfer;

use mcl_core::net::download::{DownloadConfig, DownloadTask, Downloader, sha1_hex};
use mcl_core::net::http::{HttpClient, HttpConfig};
use mcl_core::net::mirror::Mirrors;
use mcl_core::{Error, Progress};
use std::fs;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use transfer::{DATA, Fault, PREFIX, Traffic, observe};

const PREVIOUS: &[u8] = b"previous good file";

// Read through EOF even when the peer closes before Content-Length.
async fn probe(addr: SocketAddr, range: &str) -> String {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET /file HTTP/1.1\r\nHost: {addr}\r\n{range}\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn wire_distinguishes_ignored_range_from_resumed_prefix() {
    for fault in [Fault::Interrupt, Fault::IgnoreResume] {
        let (_, traffic) = observe(fault, |addr| async move {
            let first = probe(addr, "").await;
            let (head, body) = first.split_once("\r\n\r\n").unwrap();
            assert!(head.starts_with("HTTP/1.1 200 "));
            assert!(head.lines().any(|line| line == "Content-Length: 16"));
            assert_eq!(body, "01234");

            let second = probe(addr, "rAnGe: bytes=5-\r\n").await;
            let (head, body) = second.split_once("\r\n\r\n").unwrap();
            if fault == Fault::IgnoreResume {
                assert!(head.starts_with("HTTP/1.1 200 "));
                assert!(!head.contains("Content-Range:"));
                assert_eq!(body.as_bytes(), DATA);
            } else {
                assert!(head.starts_with("HTTP/1.1 206 "));
                assert!(head.contains("Content-Range: bytes 5-15/16"));
                assert_eq!(body, "56789abcdef");
            }
        })
        .await;
        assert_eq!(traffic.requests.len(), 2);
        assert_eq!(traffic.range_requests(), 1);
        assert_eq!(
            traffic.bytes_sent(),
            if fault == Fault::IgnoreResume { 21 } else { 16 }
        );
    }
}

#[tokio::test]
async fn wire_isolates_bad_content_range_overrun_and_early_eof() {
    for (fault, range, length, body) in [
        (Fault::None, "bytes 0-7/16", 8, "01234567"),
        (Fault::MalformedContentRange, "bytes invalid", 8, "01234567"),
        (Fault::Overlong, "bytes 0-7/16", 9, "012345678"),
        (Fault::Truncated, "bytes 0-7/16", 8, "0123456"),
    ] {
        let (raw, traffic) = observe(fault, |addr| probe(addr, "Range: bytes=0-7\r\n")).await;
        let (head, received) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 206 "), "{fault:?}: {head}");
        assert!(
            head.lines()
                .any(|line| line == format!("Content-Range: {range}"))
        );
        assert!(
            head.lines()
                .any(|line| line == format!("Content-Length: {length}"))
        );
        assert_eq!(received, body, "{fault:?}");
        assert_eq!(traffic.bytes_sent(), received.len());
    }
}

async fn download(
    fault: Fault,
    config: DownloadConfig,
) -> (mcl_core::Result<u64>, Vec<u8>, Traffic) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("file");
    fs::write(&dest, PREVIOUS).unwrap();
    let http = HttpClient::new(HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let downloader = Downloader::new(http, config, Progress::silent());
    let (result, traffic) = observe(fault, |addr| {
        let task = DownloadTask::new(format!("http://{addr}/file"), &dest)
            .with_size(DATA.len() as u64)
            .with_sha1(sha1_hex(DATA));
        async move { downloader.download_one(&task).await }
    })
    .await;
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    (result, fs::read(dest).unwrap(), traffic)
}

#[tokio::test]
async fn dropping_a_stalled_transfer_cleans_its_stage() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let http = HttpClient::new(HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let downloader = Downloader::new(http, DownloadConfig::default(), Progress::silent());
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("file");
    fs::write(&dest, PREVIOUS).unwrap();
    let task = DownloadTask::new(format!("http://{addr}/file"), &dest).with_size(16);
    let transfer = tokio::spawn(async move { downloader.download_one(&task).await });
    let (_socket, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    transfer.abort();
    assert!(transfer.await.unwrap_err().is_cancelled());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(fs::read(&dest).unwrap(), PREVIOUS);
}

#[cfg(unix)]
#[tokio::test]
async fn ordinary_download_publishes_with_readable_file_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("artifact");
    let http = HttpClient::new(HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let downloader = Downloader::new(http, DownloadConfig::default(), Progress::silent());
    let (result, _) = observe(Fault::None, |addr| {
        let task =
            DownloadTask::new(format!("http://{addr}/file"), &dest).with_size(DATA.len() as u64);
        async move { downloader.download_one(&task).await }
    })
    .await;

    assert_eq!(result.unwrap(), DATA.len() as u64);
    let mode = fs::metadata(&dest).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o644);
    assert_eq!(fs::read(&dest).unwrap(), DATA);
}

#[cfg(unix)]
#[tokio::test]
async fn executable_download_publishes_with_execute_bits() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("runtime");
    let http = HttpClient::new(HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let downloader = Downloader::new(http, DownloadConfig::default(), Progress::silent());
    let (result, _) = observe(Fault::None, |addr| {
        let task = DownloadTask::new(format!("http://{addr}/file"), &dest)
            .with_size(DATA.len() as u64)
            .executable(true);
        async move { downloader.download_one(&task).await }
    })
    .await;

    assert_eq!(result.unwrap(), DATA.len() as u64);
    let mode = fs::metadata(&dest).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(fs::read(&dest).unwrap(), DATA);
}

#[tokio::test]
async fn interrupted_download_resumes_or_restarts_without_appending_a_full_body() {
    for fault in [Fault::Interrupt, Fault::IgnoreResume] {
        let config = DownloadConfig {
            retries: 1,
            ..Default::default()
        };
        let (result, file, traffic) = download(fault, config).await;
        assert_eq!(result.unwrap(), DATA.len() as u64);
        assert_eq!(file, DATA);
        assert_eq!(traffic.range_requests(), 1, "{traffic:?}");
        let requests = &traffic.requests;
        assert_eq!(requests[0].range, None);
        assert_eq!(requests[0].body_bytes, PREFIX);
        assert_eq!(requests[1].range.as_deref(), Some("bytes=5-"));
        if fault == Fault::IgnoreResume {
            // A clean restart can consume the 200 directly or issue one fresh GET.
            assert_eq!(requests[1].status, 200);
            assert!((2..=3).contains(&requests.len()), "{traffic:?}");
            assert_eq!(
                traffic.bytes_sent(),
                PREFIX + (requests.len() - 1) * DATA.len()
            );
        } else {
            assert_eq!(requests[1].status, 206);
            assert_eq!(requests.len(), 2);
            assert_eq!(traffic.bytes_sent(), DATA.len());
        }
    }
}

fn segmented() -> DownloadConfig {
    DownloadConfig {
        segment_min_size: 1,
        segment_size: 8,
        max_segments: 2,
        retries: 0,
        ..Default::default()
    }
}

#[tokio::test]
async fn only_complete_segments_replace_the_previous_file() {
    for (fault, bytes) in [
        (Fault::None, 16),
        (Fault::Overlong, 17),
        (Fault::Truncated, 15),
    ] {
        let (result, file, traffic) = download(fault, segmented()).await;
        let mut ranges: Vec<_> = traffic
            .requests
            .iter()
            .map(|r| r.range.as_deref())
            .collect();
        ranges.sort_unstable();
        assert_eq!(ranges, [Some("bytes=0-7"), Some("bytes=8-15")]);
        assert_eq!(traffic.bytes_sent(), bytes, "{traffic:?}");
        if fault == Fault::None {
            assert_eq!(result.unwrap(), DATA.len() as u64);
            assert_eq!(file, DATA);
        } else {
            assert!(
                matches!(result, Err(Error::Download { .. })),
                "{fault:?}: {result:?}"
            );
            assert_eq!(file, PREVIOUS, "{fault:?}");
        }
    }
}

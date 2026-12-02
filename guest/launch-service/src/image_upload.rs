//! Binary upload transport after boot, ownership and offset admission.
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::socket::Stream;
use crate::wire::{Frame, ImageUpload, Kind, RequestId, WireError, read_counted, write_error};

pub(crate) fn receive(
    request: &ImageUpload,
    id: RequestId,
    stream: &mut Stream,
    store: impl FnOnce(&[u8]) -> Result<Value, (&'static str, &'static str)>,
) -> Result<(), WireError> {
    stream.deadline(Some(
        Instant::now() + Duration::from_millis(request.budget_ms),
    ));
    Frame::write(
        &mut *stream,
        Kind::ImageUpload,
        id,
        &json!({"offset":request.offset}),
    )
    .map_err(|error| error.at_request("image upload staging write", Kind::ImageUpload, id))?;
    // Admission bounds this allocation to IMAGE_UPLOAD_LIMIT per connection.
    let mut bytes = vec![0; request.length];
    read_counted(stream, &mut bytes, "image upload payload")
        .map_err(|error| error.at_request("image upload payload", Kind::ImageUpload, id))?;
    let result = store(&bytes);
    // Storage can consume the receive budget after the complete payload arrived.
    // Give its result a bounded reply window, as ordinary layer operations do.
    // This does not acknowledge before storage or extend the payload deadline;
    // the host retains its independent overall request deadline.
    stream.deadline(Some(Instant::now() + Duration::from_secs(2)));
    match result {
        Ok(reply) => Frame::write(stream, Kind::ImageUpload, id, &reply),
        Err((code, message)) => write_error(stream, id, code, message),
    }
    .map_err(|error| error.at_request("image upload completion write", Kind::ImageUpload, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn storage_outlasting_payload_budget_delivers_completion() {
        for reject in [false, true] {
            let (host, guest) = UnixStream::pair().unwrap();
            let worker = std::thread::spawn(move || {
                let mut guest = Stream::unix(guest, None).unwrap();
                let request = ImageUpload {
                    boot_id: "boot".into(),
                    transfer: "transfer".into(),
                    offset: 0,
                    length: 4,
                    budget_ms: 50,
                };
                receive(&request, [9; 16], &mut guest, |bytes| {
                    assert_eq!(bytes, b"data");
                    // Deterministically consume the receive budget after all bytes arrived.
                    std::thread::sleep(Duration::from_millis(80));
                    if reject {
                        Err(("layer_write_failed", "injected storage failure"))
                    } else {
                        Ok(json!({"offset":4}))
                    }
                })
            });
            let mut host = Stream::unix(host, None).unwrap();
            host.deadline(Some(Instant::now() + Duration::from_secs(2)));
            let _: Value =
                Frame::read_reply(&mut host, Kind::ImageUpload, [9; 16], "staging").unwrap();
            host.write_all(b"data").unwrap();
            let reply = Frame::read(&mut host);
            let result = worker.join().unwrap();
            assert!(result.is_ok(), "completion failed: {result:?}");
            let reply = reply.unwrap();
            assert_eq!(reply.id, [9; 16]);
            if reject {
                assert_eq!(reply.kind, Kind::Error);
                assert_eq!(
                    reply.decode::<crate::wire::ErrorReply>().unwrap().code,
                    "layer_write_failed"
                );
            } else {
                assert_eq!(
                    reply.expect::<Value>(Kind::ImageUpload, [9; 16]).unwrap()["offset"],
                    4
                );
            }
        }
    }

    #[test]
    fn stalled_payload_times_out_without_storage_or_completion() {
        let (host, guest) = UnixStream::pair().unwrap();
        let mut guest = Stream::unix(guest, None).unwrap();
        let request = ImageUpload {
            boot_id: "boot".into(),
            transfer: "transfer".into(),
            offset: 0,
            length: 4,
            budget_ms: 20,
        };
        let result = receive(&request, [8; 16], &mut guest, |_| {
            panic!("incomplete bytes reached storage")
        });
        assert!(
            matches!(result, Err(WireError::Io(ref error)) if error.kind()==std::io::ErrorKind::TimedOut)
        );
        drop(guest);
        let mut host = Stream::unix(host, None).unwrap();
        host.deadline(Some(Instant::now() + Duration::from_secs(1)));
        let _: Value = Frame::read_reply(&mut host, Kind::ImageUpload, [8; 16], "staging").unwrap();
        assert!(Frame::read(&mut host).is_err());
    }

    #[test]
    fn completion_waits_for_storage_and_disconnect_is_reported() {
        for disconnect in [false, true] {
            let (host, guest) = UnixStream::pair().unwrap();
            let (entered, storage_entered) = std::sync::mpsc::channel();
            let (release, storage_release) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let mut guest = Stream::unix(guest, None).unwrap();
                receive(
                    &ImageUpload {
                        boot_id: "boot".into(),
                        transfer: "transfer".into(),
                        offset: 0,
                        length: 4,
                        budget_ms: 1000,
                    },
                    [7; 16],
                    &mut guest,
                    |_| {
                        entered.send(()).unwrap();
                        storage_release
                            .recv_timeout(Duration::from_secs(1))
                            .unwrap();
                        Ok(json!({"offset":4}))
                    },
                )
            });
            let mut host = Stream::unix(host, None).unwrap();
            host.deadline(Some(Instant::now() + Duration::from_secs(1)));
            let _: Value =
                Frame::read_reply(&mut host, Kind::ImageUpload, [7; 16], "staging").unwrap();
            host.write_all(b"data").unwrap();
            storage_entered
                .recv_timeout(Duration::from_secs(1))
                .unwrap();
            host.deadline(Some(Instant::now() + Duration::from_millis(20)));
            assert!(
                matches!(Frame::read(&mut host), Err(WireError::Io(ref error))
                if error.kind() == std::io::ErrorKind::TimedOut)
            );
            if disconnect {
                drop(host);
                release.send(()).unwrap();
                let error = worker.join().unwrap().unwrap_err().to_string();
                assert!(error.contains("image upload completion write"), "{error}");
            } else {
                host.deadline(Some(Instant::now() + Duration::from_secs(1)));
                release.send(()).unwrap();
                let reply: Value =
                    Frame::read_reply(&mut host, Kind::ImageUpload, [7; 16], "completion").unwrap();
                assert_eq!(reply["offset"], 4);
                worker.join().unwrap().unwrap();
            }
        }
    }
}

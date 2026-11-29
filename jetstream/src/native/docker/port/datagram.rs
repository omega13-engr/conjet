use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::ensure;
use conjet_launch_service::datagram::{receive, send, MAX_DATAGRAM};

use super::{endpoint_peer, wait_listener, Endpoint, Target};

const MAX_PEERS: usize = 2;
const PEER_QUEUE: usize = 4;
const FRAME_BUDGET: Duration = Duration::from_millis(500);
const IDLE: Duration = Duration::from_secs(30);

struct Peer {
    source: SocketAddr,
    queue: SyncSender<Vec<u8>>,
    worker: JoinHandle<()>,
}

pub(super) fn serve(
    listener: UdpSocket,
    endpoint: Arc<Endpoint>,
    guest_port: u16,
    target: &Mutex<Option<Target>>,
    stopped: &AtomicBool,
) {
    let listener = Arc::new(listener);
    let mut buffer = vec![0u8; MAX_DATAGRAM + 1];
    let mut peers: Vec<Peer> = Vec::with_capacity(MAX_PEERS);
    while !stopped.load(Ordering::Acquire) {
        for index in (0..peers.len()).rev() {
            if peers[index].worker.is_finished() {
                let _ = peers.swap_remove(index).worker.join();
            }
        }
        match listener.recv_from(&mut buffer) {
            Ok((size, source)) if size <= MAX_DATAGRAM => {
                let packet = buffer[..size].to_vec();
                if let Some(index) = peers.iter().position(|peer| peer.source == source) {
                    match peers[index].queue.try_send(packet) {
                        Ok(()) | Err(TrySendError::Full(_)) => continue,
                        Err(TrySendError::Disconnected(packet)) => {
                            let _ = peers.swap_remove(index).worker.join();
                            if let Some(peer) =
                                new_peer(&listener, &endpoint, guest_port, target, source, packet)
                            {
                                peers.push(peer);
                            }
                        }
                    }
                } else if peers.len() < MAX_PEERS {
                    if let Some(peer) =
                        new_peer(&listener, &endpoint, guest_port, target, source, packet)
                    {
                        peers.push(peer);
                    }
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => wait_listener(&*listener),
            Err(_) => break,
        }
    }
    for peer in peers {
        drop(peer.queue);
        let _ = peer.worker.join();
    }
}

fn new_peer(
    listener: &Arc<UdpSocket>,
    endpoint: &Arc<Endpoint>,
    guest_port: u16,
    target: &Mutex<Option<Target>>,
    source: SocketAddr,
    packet: Vec<u8>,
) -> Option<Peer> {
    let target = target.lock().unwrap().clone()?;
    let (queue, packets) = mpsc::sync_channel(PEER_QUEUE);
    let listener = Arc::clone(listener);
    let endpoint = Arc::clone(endpoint);
    let worker = thread::Builder::new()
        .name("native-udp-relay".into())
        .spawn(move || {
            let _ = forward(
                &endpoint, &target, guest_port, &listener, source, packets, &packet,
            );
        })
        .ok()?;
    Some(Peer {
        source,
        queue,
        worker,
    })
}

fn forward(
    endpoint: &Endpoint,
    target: &Target,
    guest_port: u16,
    listener: &UdpSocket,
    source: SocketAddr,
    packets: Receiver<Vec<u8>>,
    first: &[u8],
) -> anyhow::Result<()> {
    let cancelled = || target.cancelled.load(Ordering::Acquire);
    if cancelled() {
        return Ok(());
    }
    let mut stream = endpoint_peer(endpoint)?.dial_datagram(&target.handle, guest_port)?;
    stream.deadline(Some(Instant::now() + FRAME_BUDGET));
    send(&mut stream, first)?;
    let mut idle_by = Instant::now() + IDLE;
    let mut buffer = vec![0u8; MAX_DATAGRAM];
    while !cancelled() && Instant::now() < idle_by {
        match packets.try_recv() {
            Ok(packet) => {
                stream.deadline(Some(Instant::now() + FRAME_BUDGET));
                send(&mut stream, &packet)?;
                idle_by = Instant::now() + IDLE;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Ok(()),
        }
        match stream.readable(Some(Instant::now() + Duration::from_millis(15))) {
            Ok(()) => {
                stream.deadline(Some(Instant::now() + FRAME_BUDGET));
                let Some(size) = receive(&mut stream, &mut buffer)? else {
                    return Ok(());
                };
                if cancelled() {
                    return Ok(());
                }
                match listener.send_to(&buffer[..size], source) {
                    Ok(count) => ensure!(count == size, "incomplete native UDP delivery"),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
                idle_by = Instant::now() + IDLE;
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

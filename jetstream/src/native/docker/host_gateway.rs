use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use conjet_launch_service::{relay, socket::Stream};

use super::{client, Owner, STOP};

const CONNECTIONS: usize = 4;
const IDLE: Duration = Duration::from_secs(120);
const INTERVAL: Duration = Duration::from_millis(50);

pub(super) struct Relay {
    stopped: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl Relay {
    pub(super) fn start(owner: &Arc<Owner>) -> io::Result<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        let owned_stop = Arc::clone(&stopped);
        let owner = Arc::clone(owner);
        let task = thread::Builder::new()
            .name("native-host-gateway".into())
            .spawn(move || serve(&owner, &owned_stop))?;
        Ok(Self {
            stopped,
            task: Some(task),
        })
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

fn serve(owner: &Owner, stopped: &Arc<AtomicBool>) {
    let mut active: Vec<JoinHandle<()>> = Vec::with_capacity(CONNECTIONS);
    let mut pending = None::<client::Connection>;
    let stopping = || stopped.load(Ordering::Acquire) || STOP.load(Ordering::Acquire);
    while !stopping() {
        for index in (0..active.len()).rev() {
            if active[index].is_finished() {
                let _ = active.swap_remove(index).join();
            }
        }
        if !owner.has_host_gateway_workload() {
            pending = None;
        } else if active.len() < CONNECTIONS {
            if pending.is_none() {
                pending = owner.scoped_peer().ok();
            }
            if let Some(guest) = pending.as_mut() {
                match guest.poll_host_gateway() {
                    Ok(Some(address)) => {
                        let connection = pending.take().expect("gateway request owns a peer");
                        let stop = Arc::clone(stopped);
                        if let Ok(child) = thread::Builder::new()
                            .name("native-loopback-gateway".into())
                            .spawn(move || {
                                let _ = forward(address, connection.into_host_gateway(), stop);
                            })
                        {
                            active.push(child);
                            continue;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => pending = None,
                }
            }
        }
        thread::sleep(INTERVAL);
    }
    for child in active {
        let _ = child.join();
    }
}

fn forward(address: SocketAddr, guest: Stream, stopped: Arc<AtomicBool>) -> io::Result<()> {
    // The authenticated runtime names a family and port. Only the Mac's
    // exact loopback addresses can be constructed by the host adapter.
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let host = TcpStream::connect_timeout(&address, Duration::from_millis(500))?;
    relay::pump(&host, &guest, IDLE, || {
        stopped.load(Ordering::Acquire) || STOP.load(Ordering::Acquire)
    })
}

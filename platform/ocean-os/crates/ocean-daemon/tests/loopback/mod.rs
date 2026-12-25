//! Where a test lets its real daemon listen.

use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::atomic::{AtomicU32, Ordering},
};

/// A loopback address for a daemon that is about to start.
///
/// It is not enough to let the system pick a free port and to close that socket
/// again. Until the daemon listens, another test can be given the same port. On
/// macOS a daemon that another test starts at that very moment can even inherit the
/// socket, and then holds the port for as long as it runs. So this binds nothing,
/// and uses ports below the ones that systems hand out by themselves.
pub fn free_address() -> SocketAddr {
    /// For each test program, since several may run at the same time.
    const PORTS: u32 = 64;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let first = 20_000 + std::process::id() % 180 * PORTS;
    (0..PORTS)
        .map(|_| {
            let port = first + NEXT.fetch_add(1, Ordering::Relaxed) % PORTS;
            SocketAddr::from((Ipv4Addr::LOCALHOST, port as u16))
        })
        .find(|address| TcpStream::connect(address).is_err())
        .expect("a free loopback port")
}

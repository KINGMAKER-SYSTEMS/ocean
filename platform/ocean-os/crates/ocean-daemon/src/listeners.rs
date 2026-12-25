//! The addresses that this daemon listens on: every one of `OCEAN_BIND`, and `[::1]`
//! beside `127.0.0.1`.

use std::{
    io::{self, ErrorKind},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use anyhow::Context as _;
use axum::{extract::connect_info::IntoMakeServiceWithConnectInfo, Router};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const LOOK_AGAIN: Duration = Duration::from_secs(5);

pub(crate) struct Listeners {
    open: Vec<TcpListener>,
    /// Addresses that this computer does not have now, such as that of a private
    /// network that is still off.
    awaited: Vec<SocketAddr>,
}

impl Listeners {
    /// Take the addresses. Call it before any store is opened: a second daemon must
    /// fail here, without disturbing the work of the first. The first address has to be
    /// there.
    pub(crate) async fn bind(addresses: &[SocketAddr]) -> anyhow::Result<Self> {
        let (mut open, mut awaited) = (Vec::new(), Vec::new());
        for &address in addresses {
            match TcpListener::bind(address).await {
                Ok(listener) => open.push(listener),
                Err(error) if is_missing(&error) && !open.is_empty() => {
                    tracing::warn!(%address, "this computer does not have this address yet");
                    awaited.push(address);
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("binding daemon listener at {address}"))
                }
            }
        }
        // macOS resolves `localhost` to ::1 first, and a WKWebView does not reliably go
        // on to 127.0.0.1 for an EventSource. IPv6 may be off.
        for address in addresses {
            let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, address.port()));
            if address.ip() == Ipv4Addr::LOCALHOST && !addresses.contains(&v6) {
                match TcpListener::bind(v6).await {
                    Ok(listener) => open.push(listener),
                    Err(error) => {
                        tracing::warn!(%v6, %error, "could not bind v6 loopback companion")
                    }
                }
            }
        }
        Ok(Self { open, awaited })
    }

    /// Each port of this daemon once, also of an address that is not there yet.
    pub(crate) fn ports(&self) -> Vec<u16> {
        let open = self.open.iter().filter_map(|it| it.local_addr().ok());
        let mut ports: Vec<u16> = open
            .chain(self.awaited.iter().copied())
            .map(|address| address.port())
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// Serve `app` on every address until `shutdown`, and then until its connections end.
    pub(crate) async fn serve(
        self,
        app: IntoMakeServiceWithConnectInfo<Router, SocketAddr>,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        let open = self.open.into_iter().map(Ok);
        let served = open.chain(self.awaited.into_iter().map(Err)).map(|place| {
            let (app, shutdown) = (app.clone(), shutdown.clone());
            async move {
                let listener = match place {
                    Ok(listener) => listener,
                    Err(address) => {
                        let Some(listener) = shutdown.run_until_cancelled(wait(address)).await
                        else {
                            return Ok(());
                        };
                        listener?
                    }
                };
                tracing::info!(addr = %listener.local_addr()?, "ocean-daemon listening");
                axum::serve(listener, app)
                    .with_graceful_shutdown(shutdown.cancelled_owned())
                    .await
            }
        });
        futures::future::try_join_all(served).await.map(drop)
    }
}

/// The listener at `address`, as soon as this computer has that address.
async fn wait(address: SocketAddr) -> io::Result<TcpListener> {
    loop {
        tokio::time::sleep(LOOK_AGAIN).await;
        match TcpListener::bind(address).await {
            Err(error) if is_missing(&error) => {}
            Err(error) => {
                // The other addresses go on.
                tracing::error!(%address, %error, "cannot listen on this address");
                std::future::pending::<()>().await;
            }
            listener => return listener,
        }
    }
}

fn is_missing(error: &io::Error) -> bool {
    error.kind() == ErrorKind::AddrNotAvailable
}

#[cfg(test)]
mod tests {
    use super::*;

    fn free() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
    }

    /// Reserved for documentation, so no computer has it.
    fn missing() -> SocketAddr {
        "192.0.2.1:4780".parse().unwrap()
    }

    #[tokio::test]
    async fn an_address_that_is_not_there_yet_does_not_hold_up_the_others() {
        let listeners = Listeners::bind(&[free(), missing(), free()]).await.unwrap();
        assert_eq!(listeners.awaited, [missing()]);
        let own: Vec<_> = listeners
            .open
            .iter()
            .map(|listener| listener.local_addr().unwrap())
            .filter(|address| address.is_ipv4())
            .collect();
        assert_eq!(own.len(), 2);
        let shutdown = CancellationToken::new();
        let app = Router::new().fallback(|| async { "here" });
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        let served = tokio::spawn(listeners.serve(app, shutdown.clone()));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for address in own {
            let reply = client.get(format!("http://{address}")).send();
            let reply = tokio::time::timeout(Duration::from_secs(10), reply).await;
            assert_eq!(reply.unwrap().unwrap().text().await.unwrap(), "here");
        }
        drop(client);
        shutdown.cancel();
        let served = tokio::time::timeout(Duration::from_secs(10), served).await;
        served.expect("every listener ends").unwrap().unwrap();
    }

    #[tokio::test]
    async fn the_first_address_and_a_free_port_are_needed() {
        let error = Listeners::bind(&[missing(), free()]).await.err().unwrap();
        assert!(error.to_string().contains("192.0.2.1:4780"), "{error}");
        let taken = TcpListener::bind(free()).await.unwrap();
        let taken = [free(), taken.local_addr().unwrap()];
        assert!(Listeners::bind(&taken).await.is_err());
    }
}

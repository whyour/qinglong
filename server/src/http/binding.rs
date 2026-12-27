//! Resolve the listener and the standalone health probe with the same policy.
use std::{
    env, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
};

pub(crate) fn configured(port: u16) -> io::Result<Vec<SocketAddr>> {
    let host = match env::var("BIND_HOST") {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => String::new(),
        Err(_) => return Err(io::ErrorKind::InvalidInput.into()),
    };
    addresses(&host, port)
}

fn addresses(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    // develop listens on the IPv6 wildcard first, then falls back on IPv4.
    // An explicit interface or hostname must never fall back to a wildcard.
    if host.is_empty() || host == "::" {
        return Ok(vec![
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)),
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)),
        ]);
    }
    let mut addresses: Vec<_> = (host, port).to_socket_addrs()?.collect();
    if host.parse::<IpAddr>().is_err() {
        addresses.retain(|addr| !addr.ip().is_unspecified());
    }
    if addresses.is_empty() {
        return Err(io::ErrorKind::AddrNotAvailable.into());
    }
    Ok(addresses)
}

pub(super) fn probe_target(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::from((Ipv6Addr::LOCALHOST, addr.port()))
        }
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::from((Ipv4Addr::LOCALHOST, addr.port()))
        }
        _ => addr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_fallback_and_explicit_bindings() {
        for host in ["", "::"] {
            let targets = addresses(host, 5700).unwrap();
            assert_eq!(targets[0].to_string(), "[::]:5700");
            assert_eq!(targets[1].to_string(), "0.0.0.0:5700");
            assert_eq!(probe_target(targets[0]).to_string(), "[::1]:5700");
            assert_eq!(probe_target(targets[1]).to_string(), "127.0.0.1:5700");
        }
        for host in ["localhost", "127.0.0.1", "::1"] {
            let endpoints = addresses(host, 5712).unwrap();
            assert!(!endpoints.is_empty());
            assert!(
                endpoints
                    .iter()
                    .all(|addr| addr.ip().is_loopback() && addr.port() == 5712)
            );
        }
        let interface = addresses("192.0.2.1", 5700).unwrap();
        assert_eq!(interface.len(), 1);
        assert_eq!(probe_target(interface[0]), interface[0]);
        assert!(addresses("bad\0host", 5700).is_err());
    }
}

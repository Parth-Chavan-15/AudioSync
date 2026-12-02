// sync_audio_engine/src/net.rs
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::net::{SocketAddr, UdpSocket};

/// DSCP Expedited Forwarding (`EF` = 46 << 2 = `0xB8`) maps to WMM Voice (`AC_VO`) on Wi-Fi routers.
pub const DSCP_EF_TOS: u32 = 0xB8;

/// Binds a standard UDP socket with `SO_REUSEADDR` enabled so quick reconnects never fail with
/// `EADDRINUSE` while a prior socket is still closing.
pub fn bind_reuse_udp_socket(addr: &str) -> std::io::Result<UdpSocket> {
    let parsed: SocketAddr = addr
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let domain = if parsed.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_reuse_address(true);
    sock.bind(&parsed.into())?;
    Ok(sock.into())
}

/// Applies large kernel socket buffers (`SO_RCVBUF`/`SO_SNDBUF`) and best-effort `IP_TOS` QoS
/// priority so bursty 2.4 GHz Wi-Fi deliveries and scheduler stalls do not overflow kernel queues.
pub fn tune_std_udp_socket(
    sock: &UdpSocket,
    recv_buf_bytes: Option<usize>,
    send_buf_bytes: Option<usize>,
    tos_v4: Option<u32>,
) {
    let r = SockRef::from(sock);
    if let Some(sz) = recv_buf_bytes {
        let _ = r.set_recv_buffer_size(sz);
    }
    if let Some(sz) = send_buf_bytes {
        let _ = r.set_send_buffer_size(sz);
    }
    if let Some(tos) = tos_v4 {
        let _ = r.set_tos_v4(tos);
    }
}

/// Applies socket buffer sizing and `IP_TOS` QoS priority to a Tokio async UDP socket.
pub fn tune_tokio_udp_socket(
    sock: &tokio::net::UdpSocket,
    recv_buf_bytes: Option<usize>,
    send_buf_bytes: Option<usize>,
    tos_v4: Option<u32>,
) {
    let r = SockRef::from(sock);
    if let Some(sz) = recv_buf_bytes {
        let _ = r.set_recv_buffer_size(sz);
    }
    if let Some(sz) = send_buf_bytes {
        let _ = r.set_send_buffer_size(sz);
    }
    if let Some(tos) = tos_v4 {
        let _ = r.set_tos_v4(tos);
    }
}

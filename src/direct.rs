//! Direct connection to the viewer: WebRTC data channels over UDP. See "Direct connection" in `spec/protocol.md`.

use crate::{crypto, proto::MAX_VIEWER_RECORD};
use futures_util::future::join_all;
use std::{
    collections::VecDeque,
    future::poll_fn,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    ptr::null_mut,
    sync::Arc,
    task::Poll,
    time::{Duration, Instant},
};
use str0m::{
    change::SdpOffer,
    channel::ChannelId,
    crypto::from_feature_flags,
    net::{Protocol, Receive},
    Candidate, IceConnectionState, Input, Output, Rtc,
};
use tokio::{
    io::ReadBuf,
    net::{lookup_host, UdpSocket},
    sync::mpsc,
    task::AbortHandle,
    time::{sleep_until, timeout},
};

const STUN_TRIES: usize = 3;
const STUN_WAIT: Duration = Duration::from_millis(200);
const STUN_MAGIC: [u8; 4] = 0x2112_A442_u32.to_be_bytes();
const DNS_TIMEOUT: Duration = Duration::from_secs(1);
/// If there is no connection after this, there is no direct way to the viewer.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);

/// All browsers accept messages of this size.
const CHUNK: usize = 16 << 10;
/// Data that is not acknowledged yet also counts, so a small value limits the data rate.
const SEND_BUFFER: usize = 1 << 20;
/// Messages that the session did not take yet. Above this, stop reading from the network.
const MAX_INBOX: usize = 64;

pub enum Event {
    Answer(String),
    /// Messages can be sent now.
    Open,
    Message(Vec<u8>),
    /// The addresses of the Mac and the viewer that are in use now.
    Path(SocketAddr, SocketAddr),
}

pub struct Direct {
    /// The bool selects the channel for video. Holds one message, so the session keeps the priorities.
    pub out: mpsc::Sender<(bool, Vec<u8>)>,
    /// Ends when the connection fails.
    pub events: mpsc::Receiver<Event>,
    /// The host sends here and not through the tunnel.
    pub on: bool,
    pub path: Option<(SocketAddr, SocketAddr)>,
    /// The viewer sent its last message through the tunnel.
    viewer_on: bool,
    /// Messages that came before that last message.
    early: Vec<Vec<u8>>,
    task: AbortHandle,
}

impl Direct {
    /// `stun`: `host:port` of the server that finds the public address. If empty, use only addresses of a LAN or VPN.
    pub fn start(offer: String, stun: String) -> Direct {
        let mut addresses = local_addresses();
        addresses.retain(|&ip| !stun.is_empty() || is_lan(ip));
        Direct::start_on(addresses, offer, stun)
    }

    fn start_on(addresses: Vec<IpAddr>, offer: String, stun: String) -> Direct {
        let (out, out_rx) = mpsc::channel(1);
        let (events_tx, events) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            let _ = run(addresses, offer, stun, out_rx, events_tx).await;
        });
        Direct {
            out,
            events,
            on: false,
            path: None,
            viewer_on: false,
            early: Vec::new(),
            task: task.abort_handle(),
        }
    }

    pub fn in_use(&self) -> bool {
        self.on || self.viewer_on
    }

    /// Returns the message if it is its turn.
    pub fn in_order(&mut self, message: Vec<u8>) -> Option<Vec<u8>> {
        if self.viewer_on {
            return Some(message);
        }
        self.early.push(message);
        None
    }

    /// The tunnel is empty. Returns the messages that waited for this.
    pub fn viewer_switched(&mut self) -> Vec<Vec<u8>> {
        self.viewer_on = true;
        std::mem::take(&mut self.early)
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Returns when the connection fails.
async fn run(
    addresses: Vec<IpAddr>,
    offer: String,
    stun: String,
    mut out: mpsc::Receiver<(bool, Vec<u8>)>,
    events: mpsc::Sender<Event>,
) -> Option<()> {
    let mut sockets = Vec::new();
    for ip in addresses {
        if let Ok(socket) = UdpSocket::bind((ip, 0)).await {
            sockets.push((socket.local_addr().ok()?, socket));
        }
    }
    let mut rtc = Rtc::builder()
        .set_crypto_provider(Arc::new(from_feature_flags()))
        .clear_codecs()
        .set_sctp_max_buffered_amount(SEND_BUFFER)
        .build(Instant::now());
    for (local, _) in &sockets {
        rtc.add_local_candidate(Candidate::host(*local, "udp").ok()?);
    }
    let public = async {
        match stun.as_str() {
            "" => Vec::new(),
            server => public_addresses(&sockets, server).await,
        }
    };
    let (public, offer) = tokio::join!(public, resolve_names(&offer));
    for (public, local) in public {
        rtc.add_local_candidate(Candidate::server_reflexive(public, local, "udp").ok()?);
    }
    let offer = SdpOffer::from_sdp_string(&offer).ok()?;
    let answer = rtc.sdp_api().accept_offer(offer).ok()?;
    events
        .send(Event::Answer(answer.to_sdp_string()))
        .await
        .ok()?;

    // Without this, it waits for the first packet of the viewer, and a firewall can block that packet.
    rtc.handle_input(Input::Timeout(Instant::now())).ok()?;
    let give_up = Instant::now() + OPEN_TIMEOUT;
    let (mut main, mut video) = (None, None);
    let mut inbox = VecDeque::new();
    let mut part = Vec::new();
    // The message that is being sent, and how much of it is done.
    let mut sending: Option<(ChannelId, Vec<u8>, usize)> = None;
    let mut packet = vec![0; 2000];
    let mut path = None;
    loop {
        let wake =
            loop {
                match rtc.poll_output().ok()? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(t) => {
                        // DTLS (RFC 7983) uses only the selected addresses. STUN also tries others.
                        let is_data = matches!(t.contents.first(), Some(20..=63));
                        if is_data && path != Some((t.source, t.destination)) {
                            path = Some((t.source, t.destination));
                            inbox.push_back(Event::Path(t.source, t.destination));
                        }
                        if let Some((_, socket)) = sockets.iter().find(|s| s.0 == t.source) {
                            // A lost packet is normal.
                            let _ = socket.send_to(&t.contents, t.destination).await;
                        }
                    }
                    Output::Event(event) => match event {
                        str0m::Event::ChannelOpen(id, label) => {
                            match label.as_str() {
                                "main" => main = Some(id),
                                "video" => video = Some(id),
                                _ => return None,
                            }
                            if main.is_some() && video.is_some() {
                                inbox.push_back(Event::Open);
                            }
                        }
                        str0m::Event::ChannelData(chunk) => {
                            let (last, data) = chunk.data.split_first()?;
                            part.extend_from_slice(data);
                            if part.len() > MAX_VIEWER_RECORD {
                                return None;
                            }
                            if *last == 1 {
                                inbox.push_back(Event::Message(std::mem::take(&mut part)));
                            }
                        }
                        // Before the first connection, a different pair of addresses can still work.
                        str0m::Event::IceConnectionStateChange(
                            IceConnectionState::Disconnected,
                        ) if main.is_some() => return None,
                        str0m::Event::ChannelClose(_) | str0m::Event::Closed => return None,
                        _ => {}
                    },
                }
            };
        let open = main.zip(video);
        if !rtc.is_alive() || (open.is_none() && Instant::now() > give_up) {
            return None;
        }

        if let Some((channel, message, done)) = &mut sending {
            let end = message.len().min(*done + CHUNK);
            let last = end == message.len();
            let chunk = [&[last as u8], &message[*done..end]].concat();
            if rtc.channel(*channel)?.write(true, &chunk).ok()? {
                *done = end;
                if last {
                    sending = None;
                }
                continue;
            }
            // The buffer is full. An acknowledgement from the viewer makes space.
        }

        tokio::select! {
            (local, len, source) = receive(&sockets, &mut packet), if inbox.len() < MAX_INBOX => {
                if let Ok(contents) = packet[..len].try_into() {
                    let input = Input::Receive(Instant::now(), Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: local,
                        contents,
                    });
                    // A packet that is not valid can come from anyone.
                    if rtc.accepts(&input) {
                        let _ = rtc.handle_input(input);
                    }
                }
            }
            _ = sleep_until(wake.into()) => rtc.handle_input(Input::Timeout(Instant::now())).ok()?,
            permit = events.reserve(), if !inbox.is_empty() => permit.ok()?.send(inbox.pop_front()?),
            message = out.recv(), if open.is_some() && sending.is_none() => {
                let ((is_video, message), (main, video)) = (message?, open?);
                sending = Some((if is_video { video } else { main }, message, 0));
            }
        }
    }
}

/// The local address, length and source of the next packet of any socket.
async fn receive(
    sockets: &[(SocketAddr, UdpSocket)],
    packet: &mut [u8],
) -> (SocketAddr, usize, SocketAddr) {
    poll_fn(|cx| {
        for (local, socket) in sockets {
            let mut buf = ReadBuf::new(packet);
            // macOS reports some errors of earlier packets here. The next read works.
            while let Poll::Ready(result) = socket.poll_recv_from(cx, &mut buf) {
                if let Ok(source) = result {
                    return Poll::Ready((*local, buf.filled().len(), source));
                }
            }
        }
        Poll::Pending
    })
    .await
}

// ── Addresses ────────────────────────────────────────────────────────────────

/// Of all networks that are up, but not loopback and link-local.
fn local_addresses() -> Vec<IpAddr> {
    let mut found = Vec::new();
    let mut list = null_mut();
    // SAFETY: on success, `list` is a valid linked list until `freeifaddrs`, and the family gives
    // the type of each address.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut next = list;
        while let Some(interface) = next.as_ref() {
            next = interface.ifa_next;
            let flags = interface.ifa_flags as i32;
            let address = interface.ifa_addr;
            if flags & libc::IFF_UP == 0 || address.is_null() {
                continue;
            }
            match i32::from((*address).sa_family) {
                libc::AF_INET => {
                    let v4 = (*address.cast::<libc::sockaddr_in>()).sin_addr.s_addr;
                    found.push(IpAddr::from(v4.to_ne_bytes()));
                }
                libc::AF_INET6 => {
                    let v6 = (*address.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr;
                    found.push(IpAddr::from(v6));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(list);
    }
    found.retain(|ip| {
        !ip.is_loopback()
            && match ip {
                IpAddr::V4(v4) => !v4.is_link_local(),
                IpAddr::V6(v6) => !v6.is_unicast_link_local(),
            }
    });
    found
}

fn is_lan(ip: IpAddr) -> bool {
    match ip {
        // 100.64.0.0/10 is for VPNs such as Tailscale.
        IpAddr::V4(v4) => v4.is_private() || (v4.octets()[0] == 100 && v4.octets()[1] & 0xC0 == 64),
        IpAddr::V6(v6) => v6.is_unique_local(),
    }
}

/// Browsers hide local addresses behind mDNS names. Replaces the names with the addresses, or removes the line.
async fn resolve_names(offer: &str) -> String {
    let lines = offer.split_inclusive('\n').map(|line| async move {
        let name = line.split(' ').nth(4).filter(|n| n.ends_with(".local"));
        let Some(name) = name.filter(|_| line.starts_with("a=candidate:")) else {
            return line.to_owned();
        };
        match timeout(DNS_TIMEOUT, lookup_host((name, 0))).await {
            Ok(Ok(mut found)) => match found.next() {
                Some(address) => line.replacen(name, &address.ip().to_string(), 1),
                None => String::new(),
            },
            _ => String::new(),
        }
    });
    join_all(lines).await.concat()
}

/// Asks the STUN server. Returns the public and the local address. Not for IPv6, which has no NAT.
async fn public_addresses(
    sockets: &[(SocketAddr, UdpSocket)],
    server: &str,
) -> Vec<(SocketAddr, SocketAddr)> {
    let Ok(Ok(mut servers)) = timeout(DNS_TIMEOUT, lookup_host(server)).await else {
        return Vec::new();
    };
    let Some(server) = servers.find(SocketAddr::is_ipv4) else {
        return Vec::new();
    };
    let ask = sockets.iter().filter(|s| s.0.is_ipv4()).map(|s| async {
        let public = ask_stun(&s.1, server).await.ok()??;
        Some((public, s.0))
    });
    join_all(ask).await.into_iter().flatten().collect()
}

/// An error means that the socket has no way to the server.
async fn ask_stun(socket: &UdpSocket, server: SocketAddr) -> io::Result<Option<SocketAddr>> {
    let mut request = [0; 20];
    request[1] = 1; // Binding
    request[4..8].copy_from_slice(&STUN_MAGIC);
    crypto::random(&mut request[8..]);
    let mut reply = [0; 512];
    for _ in 0..STUN_TRIES {
        socket.send_to(&request, server).await?;
        if let Ok(result) = timeout(STUN_WAIT, socket.recv_from(&mut reply)).await {
            let found = mapped_address(&reply[..result?.0], &request);
            if found.is_some() {
                return Ok(found);
            }
        }
    }
    Ok(None)
}

/// XOR-MAPPED-ADDRESS (IPv4) of a Binding response (RFC 5389).
fn mapped_address(reply: &[u8], request: &[u8; 20]) -> Option<SocketAddr> {
    if reply.get(..2)? != [1, 1] || reply.get(4..20)? != &request[4..] {
        return None;
    }
    let mut rest = &reply[20..];
    loop {
        let (head, tail) = rest.split_first_chunk::<4>()?;
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let value = tail.get(..len)?;
        if head[..2] == [0, 0x20] && len == 8 && value[1] == 1 {
            let port = u16::from_be_bytes([value[2] ^ STUN_MAGIC[0], value[3] ^ STUN_MAGIC[1]]);
            let ip: [u8; 4] = std::array::from_fn(|i| value[4 + i] ^ STUN_MAGIC[i]);
            return Some((Ipv4Addr::from(ip), port).into());
        }
        rest = tail.get(len.next_multiple_of(4)..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::change::SdpAnswer;

    // RFC 5769, 2.2 has the same address and port.
    #[test]
    fn reads_the_public_address() {
        let mut request = [7; 20];
        request[4..8].copy_from_slice(&STUN_MAGIC);
        let mut reply = [&[1, 1, 0, 20], &request[4..]].concat();
        reply.extend([0x80, 0x22, 0, 3, b'a', b'b', b'c', 0]); // SOFTWARE, with padding
        reply.extend([0, 0x20, 0, 8, 0, 1, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        let want = "192.0.2.1:32853".parse().unwrap();
        assert_eq!(mapped_address(&reply, &request), Some(want));
        for len in 0..reply.len() {
            assert_eq!(mapped_address(&reply[..len], &request), None);
        }
        request[19] = 0;
        assert_eq!(mapped_address(&reply, &request), None, "other request");
    }

    #[test]
    fn knows_lan_and_vpn_addresses() {
        for ip in [
            "192.168.1.2",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.1.1",
            "fd7a::1",
        ] {
            assert!(is_lan(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "100.63.0.1", "100.128.0.1", "2001:db8::1"] {
            assert!(!is_lan(ip.parse().unwrap()), "{ip}");
        }
        assert!(local_addresses().iter().all(|ip| !ip.is_loopback()));
    }

    #[tokio::test]
    async fn a_bad_offer_ends_it() {
        let mut direct = Direct::start_on(Vec::new(), "nonsense".into(), String::new());
        assert!(direct.events.recv().await.is_none());
    }

    /// A viewer with one socket on loopback. It returns each message, and drops each 50th packet that it gets.
    async fn viewer(
        socket: UdpSocket,
        mut rtc: Rtc,
        channels: [ChannelId; 2],
        mut done: mpsc::Receiver<()>,
    ) {
        let local = socket.local_addr().unwrap();
        let mut packet = vec![0; 2000];
        let mut back = VecDeque::new();
        let mut count = 0;
        loop {
            let wake = loop {
                match rtc.poll_output().unwrap() {
                    Output::Timeout(at) => break at,
                    Output::Transmit(t) => {
                        let _ = socket.send_to(&t.contents, t.destination).await;
                    }
                    Output::Event(str0m::Event::ChannelData(d)) => {
                        assert!(channels.contains(&d.id));
                        back.push_back(d.data);
                    }
                    Output::Event(_) => {}
                }
            };
            if let Some(data) = back.front() {
                if rtc.channel(channels[0]).unwrap().write(true, data).unwrap() {
                    back.pop_front();
                    continue;
                }
            }
            tokio::select! {
                result = socket.recv_from(&mut packet) => {
                    let (len, source) = result.unwrap();
                    count += 1;
                    if count % 50 == 0 {
                        continue;
                    }
                    let contents = packet[..len].try_into().unwrap();
                    let receive = Receive { proto: Protocol::Udp, source, destination: local, contents };
                    rtc.handle_input(Input::Receive(Instant::now(), receive)).unwrap();
                }
                _ = sleep_until(wake.into()) => rtc.handle_input(Input::Timeout(Instant::now())).unwrap(),
                _ = done.recv() => return,
            }
        }
    }

    #[tokio::test]
    async fn large_messages_arrive_in_order_with_packet_loss() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut rtc = Rtc::builder()
            .set_crypto_provider(Arc::new(from_feature_flags()))
            .set_sctp_max_buffered_amount(SEND_BUFFER)
            .build(Instant::now());
        let local = socket.local_addr().unwrap();
        rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
        let mut change = rtc.sdp_api();
        let channels = ["main", "video"].map(|label| change.add_channel(label.into()));
        let (offer, pending) = change.apply().unwrap();
        // As in a browser that hides its address.
        let hidden = "a=candidate:1 1 udp 2113937151 0a1b.local 50000 typ host\r\n";
        let offer = offer.to_sdp_string() + hidden;

        let mut direct = Direct::start_on(vec![local.ip()], offer, String::new());
        let Some(Event::Answer(answer)) = direct.events.recv().await else {
            panic!("no answer");
        };
        let answer = SdpAnswer::from_sdp_string(&answer).unwrap();
        rtc.sdp_api().accept_answer(pending, answer).unwrap();
        let (stop, done) = mpsc::channel(1);
        let viewer = tokio::spawn(viewer(socket, rtc, channels, done));

        let test = async {
            match direct.events.recv().await {
                Some(Event::Path(mac, viewer)) => {
                    assert_eq!((mac.ip(), viewer), (local.ip(), local))
                }
                _ => panic!("no path"),
            }
            assert!(matches!(direct.events.recv().await, Some(Event::Open)));
            for n in 0..8u8 {
                let message = vec![n; 1 + usize::from(n) * 25_000];
                direct
                    .out
                    .send((n % 2 == 0, message.clone()))
                    .await
                    .unwrap();
                match direct.events.recv().await {
                    Some(Event::Message(back)) => assert!(back == message, "message {n}"),
                    _ => panic!("no message {n}"),
                }
            }
            // The viewer is gone, so the connection must end.
            stop.send(()).await.unwrap();
            assert!(direct.events.recv().await.is_none());
        };
        timeout(Duration::from_secs(50), test)
            .await
            .expect("in time");
        viewer.await.unwrap();
    }

    #[tokio::test]
    async fn messages_wait_for_the_end_of_the_tunnel() {
        let mut direct = Direct::start_on(Vec::new(), String::new(), String::new());
        assert!(!direct.in_use());
        assert_eq!(direct.in_order(vec![1]), None);
        assert_eq!(direct.in_order(vec![2]), None);
        assert_eq!(direct.viewer_switched(), [[1], [2]]);
        assert_eq!(direct.in_order(vec![3]), Some(vec![3]));
        assert!(direct.in_use());
    }
}

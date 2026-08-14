use std::{
    collections::HashMap,
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use crate::state::ProcessSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectionProtocol {
    Tcp,
    Tcp6,
    Udp,
    Udp6,
}

impl ConnectionProtocol {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Tcp6 => "TCP6",
            Self::Udp => "UDP",
            Self::Udp6 => "UDP6",
        }
    }

    const fn is_tcp(self) -> bool {
        matches!(self, Self::Tcp | Self::Tcp6)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionSnapshot {
    pub protocol: ConnectionProtocol,
    pub local_address: String,
    pub remote_address: String,
    pub state: String,
    pub pid: Option<u32>,
    pub process_name: String,
}

#[derive(Debug)]
struct RawConnection {
    protocol: ConnectionProtocol,
    local_address: String,
    remote_address: String,
    state: String,
    inode: u64,
}

pub fn collect_connections(processes: &[ProcessSnapshot]) -> Vec<ConnectionSnapshot> {
    let owners = socket_owners(processes);
    let mut connections = Vec::new();
    for (path, protocol) in [
        ("/proc/net/tcp", ConnectionProtocol::Tcp),
        ("/proc/net/tcp6", ConnectionProtocol::Tcp6),
        ("/proc/net/udp", ConnectionProtocol::Udp),
        ("/proc/net/udp6", ConnectionProtocol::Udp6),
    ] {
        let Ok(contents) = fs::read_to_string(path) else {
            continue;
        };
        connections.extend(parse_proc_net(protocol, &contents).into_iter().map(|raw| {
            let owner = owners.get(&raw.inode);
            ConnectionSnapshot {
                protocol: raw.protocol,
                local_address: raw.local_address,
                remote_address: raw.remote_address,
                state: raw.state,
                pid: owner.map(|(pid, _)| *pid),
                process_name: owner
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| "Unknown".to_owned()),
            }
        }));
    }
    connections.sort_by(|left, right| {
        left.protocol
            .cmp(&right.protocol)
            .then_with(|| left.local_address.cmp(&right.local_address))
            .then_with(|| left.remote_address.cmp(&right.remote_address))
            .then_with(|| left.pid.cmp(&right.pid))
    });
    connections
}

fn socket_owners(processes: &[ProcessSnapshot]) -> HashMap<u64, (u32, String)> {
    let mut ordered = processes.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|process| process.identity.pid);
    let mut owners = HashMap::new();
    for process in ordered {
        let path = format!("/proc/{}/fd", process.identity.pid);
        let Ok(entries) = fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(target) = fs::read_link(entry.path()) else {
                continue;
            };
            let Some(inode) = parse_socket_inode(&target.to_string_lossy()) else {
                continue;
            };
            owners
                .entry(inode)
                .or_insert_with(|| (process.identity.pid, process.name.clone()));
        }
    }
    owners
}

fn parse_socket_inode(target: &str) -> Option<u64> {
    target
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

fn parse_proc_net(protocol: ConnectionProtocol, contents: &str) -> Vec<RawConnection> {
    contents
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 10 {
                return None;
            }
            Some(RawConnection {
                protocol,
                local_address: parse_endpoint(fields[1])?,
                remote_address: parse_endpoint(fields[2])?,
                state: connection_state(protocol, fields[3]).to_owned(),
                inode: fields[9].parse().ok()?,
            })
        })
        .collect()
}

fn parse_endpoint(value: &str) -> Option<String> {
    let (address, port) = value.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let ip = match address.len() {
        8 => {
            let value = u32::from_str_radix(address, 16).ok()?;
            IpAddr::V4(Ipv4Addr::from(value.to_le_bytes()))
        }
        32 => {
            let mut bytes = [0_u8; 16];
            for (index, chunk) in address.as_bytes().chunks_exact(8).enumerate() {
                let chunk = std::str::from_utf8(chunk).ok()?;
                let value = u32::from_str_radix(chunk, 16).ok()?;
                bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
            IpAddr::V6(Ipv6Addr::from(bytes))
        }
        _ => return None,
    };
    if ip.is_unspecified() && port == 0 {
        Some("*".to_owned())
    } else {
        Some(SocketAddr::new(ip, port).to_string())
    }
}

fn connection_state(protocol: ConnectionProtocol, code: &str) -> &'static str {
    if !protocol.is_tcp() {
        return match code {
            "01" => "Established",
            "07" => "Unconnected",
            _ => "Unknown",
        };
    }
    match code {
        "01" => "Established",
        "02" => "SYN sent",
        "03" => "SYN received",
        "04" => "FIN wait 1",
        "05" => "FIN wait 2",
        "06" => "Time wait",
        "07" => "Closed",
        "08" => "Close wait",
        "09" => "Last ACK",
        "0A" => "Listening",
        "0B" => "Closing",
        "0C" => "New SYN received",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipv4_ipv6_and_socket_inodes() {
        assert_eq!(
            parse_endpoint("0100007F:1F90").as_deref(),
            Some("127.0.0.1:8080")
        );
        assert_eq!(
            parse_endpoint("00000000000000000000000001000000:01BB").as_deref(),
            Some("[::1]:443")
        );
        assert_eq!(parse_endpoint("00000000:0000").as_deref(), Some("*"));
        assert_eq!(parse_socket_inode("socket:[12345]"), Some(12_345));
        assert_eq!(parse_socket_inode("pipe:[12345]"), None);
    }

    #[test]
    fn parses_proc_net_rows_and_states() {
        let fixture = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
  0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 0 4242 1 0000000000000000 100 0 0 10 0\n";
        let parsed = parse_proc_net(ConnectionProtocol::Tcp, fixture);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].local_address, "127.0.0.1:8080");
        assert_eq!(parsed[0].remote_address, "*");
        assert_eq!(parsed[0].state, "Listening");
        assert_eq!(parsed[0].inode, 4_242);
    }
}

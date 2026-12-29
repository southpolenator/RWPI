use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::ops::Range;

use super::{remote, tr, Socket, TcpState};

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Search {
    Any,
    Query {
        local_port: Option<u16>,
        fragment: String,
        parsed: Option<IpAddr>,
    },
    Scoped(Ipv6Addr, u32),
    Invalid,
}

impl Search {
    pub(super) fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            Self::Any
        } else if let Some((ip, scope)) = text.split_once('%') {
            match (ip.parse(), scope.parse()) {
                (Ok(ip), Ok(id)) if scope.bytes().all(|b| b.is_ascii_digit()) => {
                    Self::Scoped(ip, id)
                }
                _ => Self::Invalid,
            }
        } else if text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b'.' | b':'))
        {
            let local_port = text.parse().ok();
            if local_port.is_none() && text.bytes().all(|b| b.is_ascii_digit()) {
                return Self::Invalid;
            }
            Self::Query {
                local_port,
                fragment: text.to_ascii_lowercase(),
                parsed: text.parse::<IpAddr>().ok().map(|ip| ip.to_canonical()),
            }
        } else {
            Self::Invalid
        }
    }

    pub(super) fn matches_port(&self, port: u16) -> bool {
        matches!(self, Self::Query { local_port: Some(p), .. } if *p == port)
    }

    fn exact_address(&self, endpoint: SocketAddr) -> bool {
        match self {
            Self::Query {
                parsed: Some(ip), ..
            } => *ip == endpoint.ip().to_canonical(),
            Self::Scoped(ip, scope) => {
                matches!(endpoint, SocketAddr::V6(v6) if v6.ip() == ip && v6.scope_id() == *scope)
            }
            _ => false,
        }
    }

    fn matches(&self, socket: Socket) -> bool {
        let matches_ip = |endpoint: SocketAddr| {
            self.exact_address(endpoint)
                || matches!(self, Self::Query { fragment, .. } if endpoint.ip().to_string().contains(fragment))
        };
        *self == Self::Any
            || self.matches_port(socket.local().port())
            || matches_ip(socket.local())
            || remote(socket).is_some_and(matches_ip)
    }

    pub(super) fn address_highlights(&self, endpoint: SocketAddr, text: &str) -> Vec<Range<usize>> {
        // The scope suffix only participates in explicit scoped searches.
        let ip = text.split_once('%').map_or(text, |(ip, _)| ip);
        if let Self::Query { fragment, .. } = self {
            let ranges: Vec<_> = ip
                .match_indices(fragment)
                .map(|(start, hit)| start..start + hit.len())
                .collect();
            if !ranges.is_empty() {
                return ranges;
            }
        }
        // Equivalent IPv6 spellings may have no literal substring in common.
        let len = if matches!(self, Self::Scoped(..)) {
            text.len()
        } else {
            ip.len()
        };
        self.exact_address(endpoint)
            .then_some(0..len)
            .into_iter()
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Value {
    Tcp,
    Udp,
    V4,
    V6,
    Loopback,
    Wildcard,
    Specific,
    Bound,
    State(TcpState),
}

use Value::*;

impl Value {
    pub(super) fn label(self) -> &'static str {
        match self {
            Tcp => "TCP",
            Udp => "UDP",
            V4 => "IPv4",
            V6 => "IPv6",
            Loopback => tr::loopback(),
            Wildcard => tr::all_interfaces(),
            Specific => tr::specific_address(),
            Bound => tr::bound(),
            State(TcpState::FinWait1) => "FIN_WAIT_1",
            State(TcpState::FinWait2) => "FIN_WAIT_2",
            State(TcpState::LastAck) => "LAST_ACK",
            State(state) => tr::tcp_state(state),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Field {
    Protocol,
    Version,
    Scope,
    State,
}

impl Field {
    pub(super) const ALL: [Self; 4] = [Self::Protocol, Self::Version, Self::Scope, Self::State];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Protocol => tr::protocol(),
            Self::Version => "IP",
            Self::Scope => tr::scope(),
            Self::State => tr::state(),
        }
    }

    pub(super) fn choices(self) -> &'static [Value] {
        use TcpState::*;
        match self {
            Self::Protocol => &[Tcp, Udp],
            Self::Version => &[V4, V6],
            Self::Scope => &[Loopback, Wildcard, Specific],
            Self::State => &[
                State(Listen),
                State(Established),
                Bound,
                State(SynSent),
                State(SynReceived),
                State(TimeWait),
                State(CloseWait),
                State(FinWait1),
                State(FinWait2),
                State(Closing),
                State(LastAck),
                State(Closed),
                State(DeleteTcb),
            ],
        }
    }

    pub(super) fn value(self, socket: Socket) -> Value {
        match self {
            Self::Protocol => match socket {
                Socket::Udp { .. } => Udp,
                Socket::Tcp { .. } => Tcp,
            },
            Self::Version => {
                if socket.local().is_ipv4() {
                    V4
                } else {
                    V6
                }
            }
            Self::Scope => {
                let ip = socket.local().ip().to_canonical();
                if ip.is_loopback() {
                    Loopback
                } else if ip.is_unspecified() {
                    Wildcard
                } else {
                    Specific
                }
            }
            Self::State => match socket {
                Socket::Tcp { state, .. } => State(state),
                Socket::Udp { .. } => Bound,
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Preset {
    Listening,
    Active,
    Loopback,
    All,
}

impl Preset {
    pub(super) const ALL: [Self; 4] = [Self::Listening, Self::Active, Self::Loopback, Self::All];
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Listening => tr::listening_tcp_ports(),
            Self::Active => tr::established_state(),
            Self::Loopback => tr::loopback(),
            Self::All => tr::all(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Filter {
    pub search: Search,
    // An empty group accepts every value. Groups are combined with AND.
    groups: [Vec<Value>; 4],
}

impl Default for Filter {
    fn default() -> Self {
        Self::new(Preset::All)
    }
}

impl Filter {
    pub(super) fn new(preset: Preset) -> Self {
        let mut filter = Self {
            search: Search::Any,
            groups: Default::default(),
        };
        filter.preset(preset);
        filter
    }

    pub(super) fn current_preset(&self) -> Option<Preset> {
        Preset::ALL
            .into_iter()
            .find(|&preset| Self::new(preset).groups == self.groups)
    }

    pub(super) fn preset(&mut self, preset: Preset) {
        self.groups = Default::default();
        match preset {
            Preset::Listening => self.toggle(Field::State, Some(State(TcpState::Listen))),
            Preset::Active => self.toggle(Field::State, Some(State(TcpState::Established))),
            Preset::Loopback => self.toggle(Field::Scope, Some(Loopback)),
            Preset::All => {}
        }
    }

    pub(super) fn selected(&self, field: Field) -> &[Value] {
        &self.groups[field as usize]
    }

    pub(super) fn toggle(&mut self, field: Field, value: Option<Value>) {
        let group = &mut self.groups[field as usize];
        let Some(value) = value else {
            group.clear();
            return;
        };
        if let Some(i) = group.iter().position(|&v| v == value) {
            group.remove(i);
        } else {
            group.push(value);
            if group.len() == field.choices().len() {
                group.clear();
            }
        }
        // Choosing UDP from the listener preset should immediately show UDP.
        let states = self.selected(Field::State);
        let incompatible = match self.selected(Field::Protocol) {
            [Udp] => !states.is_empty() && !states.contains(&Bound),
            [Tcp] => states == [Bound],
            _ => false,
        };
        if incompatible {
            let other = if field == Field::State {
                Field::Protocol
            } else {
                Field::State
            };
            self.groups[other as usize].clear();
        }
    }

    pub(super) fn matches(&self, socket: Socket) -> bool {
        self.search.matches(socket)
            && Field::ALL.into_iter().all(|field| {
                let selected = self.selected(field);
                selected.is_empty() || selected.contains(&field.value(socket))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp(local: &str, state: TcpState) -> Socket {
        Socket::Tcp {
            local: local.parse().unwrap(),
            remote: "127.0.0.1:80".parse().unwrap(),
            state,
        }
    }

    #[test]
    fn presets_and_address_filters_distinguish_wildcards_from_loopback() {
        let mut filter = Filter::new(Preset::Listening);
        let wildcard = tcp("[::]:80", TcpState::Listen);
        let lan = tcp("192.0.2.5:80", TcpState::Listen);
        let local = tcp("127.1.2.3:80", TcpState::Established);
        let udp = Socket::Udp {
            local: "[::1]:80".parse().unwrap(),
        };
        assert!(filter.matches(lan) && filter.matches(wildcard));
        assert!(!filter.matches(udp) && !filter.matches(local));
        filter.preset(Preset::Active);
        assert!(filter.matches(local) && !filter.matches(lan));
        filter.preset(Preset::Loopback);
        assert!(filter.matches(local) && filter.matches(udp));
        assert!(filter.matches(tcp("[::ffff:127.0.0.1]:80", TcpState::Listen)));
        assert!(!filter.matches(lan) && !filter.matches(wildcard));
        filter.toggle(Field::Scope, Some(Wildcard));
        filter.toggle(Field::Version, Some(V6));
        assert!(filter.matches(wildcard) && filter.matches(udp) && !filter.matches(local));
        filter.preset(Preset::All);
        assert!([local, lan, udp, wildcard]
            .into_iter()
            .all(|s| filter.matches(s)));
    }

    #[test]
    fn ip_search_matches_either_endpoint_and_respects_the_preset() {
        let mut filter = Filter::new(Preset::Listening);
        let listener = tcp("192.0.2.5:80", TcpState::Listen);
        let connection = tcp("192.0.2.5:8080", TcpState::Established);
        filter.search = Search::parse(" 127.0.0.1 ");
        assert!(!filter.matches(listener));
        assert!(!filter.matches(connection));
        filter.preset(Preset::All);
        assert!(filter.matches(connection));
        assert!(!filter.matches(listener));
        filter.search = Search::parse("192.0.2.5");
        assert!(filter.matches(listener) && filter.matches(connection));
        assert!(filter.matches(Socket::Udp {
            local: "192.0.2.5:53".parse().unwrap(),
        }));
        assert!(filter.matches(tcp("192.0.2.50:80", TcpState::Listen)));
        assert!(filter.matches(tcp("[::ffff:192.0.2.5]:80", TcpState::Listen)));
    }

    #[test]
    fn digits_match_ip_fragments_before_the_first_dot_and_exact_local_ports() {
        let lan = tcp("192.168.12.70:137", TcpState::Listen);
        let loopback = tcp("127.0.0.1:6059", TcpState::Listen);
        let connection = tcp("192.168.12.70:5000", TcpState::Established);
        for query in ["1", "19", "192", "192.", "168"] {
            assert!(Search::parse(query).matches(lan), "{query}");
        }
        for query in ["127", "127."] {
            let search = Search::parse(query);
            assert!(search.matches(loopback));
            assert!(search.matches(connection));
            assert!(!search.matches(lan));
        }
        let search = Search::parse("192");
        assert!(search.matches(tcp("0.0.0.0:192", TcpState::Listen)));
        assert!(!search.matches(tcp("0.0.0.0:1920", TcpState::Listen)));
        assert!(Search::parse("2001").matches(tcp("[2001:db8::1]:80", TcpState::Listen)));
    }

    #[test]
    fn ip_fragments_match_inside_either_address_without_matching_ports() {
        let socket = Socket::Tcp {
            local: "192.168.12.30:8080".parse().unwrap(),
            remote: "203.0.113.45:443".parse().unwrap(),
            state: TcpState::Established,
        };
        for query in [
            "192.",
            " 68.12 ",
            ".30",
            "203.0",
            "0.113.",
            ".45",
            "203.0.113.4",
        ] {
            assert!(Search::parse(query).matches(socket), "{query}");
        }
        for query in ["192.169", "0.114", "808", ":443", "443"] {
            assert!(!Search::parse(query).matches(socket), "{query}");
        }
    }

    #[test]
    fn ipv6_search_matches_equivalent_spellings_and_optional_scope() {
        let socket = Socket::Tcp {
            local: "[2001:db8::1]:5000".parse().unwrap(),
            remote: "[fe80::2%4]:443".parse().unwrap(),
            state: TcpState::Established,
        };
        for query in [
            "2001:0DB8:0:0:0:0:0:1",
            "FE80::2",
            "fe80::2%4",
            "DB8",
            "db8::",
            "E80:",
            "::",
        ] {
            assert!(Search::parse(query).matches(socket), "{query}");
        }
        for query in ["fe80::2%5", "fe80::3", "443"] {
            assert!(!Search::parse(query).matches(socket), "{query}");
        }
        for invalid in ["fe80::2%", "fe80::2%+4", "192.0.2.1%4", "example.org"] {
            assert_eq!(Search::parse(invalid), Search::Invalid);
        }
    }

    #[test]
    fn combine_states_and_keep_port_search_local_and_exact() {
        let mut filter = Filter::new(Preset::Listening);
        filter.search = Search::parse(" 080 ");
        assert!(filter.current_preset() == Some(Preset::Listening));
        filter.toggle(Field::State, Some(State(TcpState::Established)));
        assert!(filter.current_preset().is_none());
        assert!(filter.matches(tcp("127.0.0.1:80", TcpState::Listen)));
        assert!(filter.matches(tcp("127.0.0.1:80", TcpState::Established)));
        assert!(!filter.matches(tcp("127.0.0.1:8080", TcpState::Established)));
        filter.toggle(Field::Protocol, Some(Udp));
        assert!(filter.matches(Socket::Udp {
            local: "127.0.0.1:80".parse().unwrap()
        }));
        filter.toggle(Field::State, Some(State(TcpState::TimeWait)));
        assert!(filter.matches(tcp("127.0.0.1:80", TcpState::TimeWait)));
        assert_eq!(Search::parse(""), Search::Any);
        for invalid in ["-1", "+1", "65536", "tcp"] {
            assert_eq!(Search::parse(invalid), Search::Invalid);
        }
        assert!(Search::parse("65535").matches(tcp("127.0.0.1:65535", TcpState::Listen)));
        assert!(Search::parse("0").matches(tcp("192.168.1.1:0", TcpState::Listen)));
    }
}

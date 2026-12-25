use super::{tr, Socket, TcpState};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Port {
    Any,
    Exact(u16),
    Invalid,
}

impl Port {
    pub(super) fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            Self::Any
        } else if text.bytes().all(|b| b.is_ascii_digit()) {
            text.parse().map(Self::Exact).unwrap_or(Self::Invalid)
        } else {
            Self::Invalid
        }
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
    pub port: Port,
    // An empty group accepts every value. Groups are combined with AND.
    groups: [Vec<Value>; 4],
}

impl Filter {
    pub(super) fn new(preset: Preset) -> Self {
        let mut filter = Self {
            port: Port::Any,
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
        (self.port == Port::Any || self.port == Port::Exact(socket.local().port()))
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
    fn combine_states_and_keep_port_search_local_and_exact() {
        let mut filter = Filter::new(Preset::Listening);
        filter.port = Port::parse(" 080 ");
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
        assert_eq!(Port::parse(""), Port::Any);
        for invalid in ["-1", "+1", "80.0", "65536", "tcp"] {
            assert_eq!(Port::parse(invalid), Port::Invalid);
        }
        assert_eq!(Port::parse("65535"), Port::Exact(65535));
        assert_eq!(Port::parse("0"), Port::Exact(0));
    }
}

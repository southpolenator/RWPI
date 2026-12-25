use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, WeakEntity};
use rwpi_data::collectors::network::hostname;

use super::{Col, PortsView};

/// Share lookups across connections to different ports, keeping IPv6 zone IDs.
fn address(mut endpoint: SocketAddr) -> SocketAddr {
    endpoint.set_port(0);
    endpoint
}

/// Deliberately conservative for external links. Exclude private, shared,
/// documentation, multicast and special-use blocks in the IANA registries.
pub(super) fn ipinfo(ip: IpAddr) -> Option<String> {
    let ip = ip.to_canonical();
    let public = match ip {
        IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_documentation()
                && !matches!(
                    v4.octets(),
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                )
        }
        IpAddr::V6(v6) => {
            matches!(v6.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    v6.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    };
    public.then(|| format!("https://ipinfo.io/{ip}"))
}

struct Entry {
    expires: Instant,
    name: Option<String>,
}

const MAX_LOOKUPS: usize = 4;

struct Batch {
    queue: VecDeque<SocketAddr>,
    // Includes any lookups already running when the user started the batch.
    remaining: HashSet<SocketAddr>,
    total: usize,
}

#[derive(Default)]
pub(super) struct Names {
    pub automatic: bool,
    cache: HashMap<SocketAddr, Entry>,
    pending: HashSet<SocketAddr>,
    requests: VecDeque<SocketAddr>,
    batch: Option<Batch>,
    refresh_scheduled: bool,
}

impl Names {
    fn start(&mut self, endpoints: impl Iterator<Item = SocketAddr>) {
        let mut remaining = HashSet::new();
        let mut queue = VecDeque::new();
        for ip in endpoints.map(address) {
            if self.pending.contains(&ip) {
                remaining.insert(ip);
            } else if self.ready(ip) && remaining.insert(ip) {
                queue.push_back(ip);
            }
        }
        let total = remaining.len();
        self.batch = (total > 0).then_some(Batch {
            queue,
            remaining,
            total,
        });
    }

    pub(super) fn progress(&self) -> Option<(usize, usize)> {
        let batch = self.batch.as_ref()?;
        Some((batch.total - batch.remaining.len(), batch.total))
    }

    pub(super) fn cancel(&mut self) {
        // GetNameInfoW is synchronous. Let already dispatched calls finish
        // and populate the cache, but discard all unstarted batch work.
        self.batch = None;
    }

    fn can_auto(&self, remote: SocketAddr) -> bool {
        self.automatic
            && self.batch.is_none()
            && self.pending.len() < MAX_LOOKUPS
            && self.ready(remote)
    }

    fn next_lookup(&mut self) -> Option<SocketAddr> {
        if self.pending.len() >= MAX_LOOKUPS {
            return None;
        }
        // A single explicit request takes precedence over the backlog.
        loop {
            let ip = if let Some(ip) = self.requests.pop_front() {
                ip
            } else {
                let batch = self.batch.as_mut()?;
                let ip = batch.queue.pop_front()?;
                if !batch.remaining.contains(&ip) {
                    continue;
                }
                ip
            };
            if self.ready(ip) {
                self.pending.insert(ip);
                return Some(ip);
            }
        }
    }

    fn get(&self, remote: SocketAddr) -> Option<&str> {
        if remote.ip().to_canonical().is_loopback() {
            return Some("localhost");
        }
        self.cache
            .get(&address(remote))
            .filter(|e| e.expires > Instant::now())?
            .name
            .as_deref()
    }

    pub(super) fn display(&self, remote: SocketAddr) -> Option<String> {
        if remote.ip().to_canonical().is_unspecified() {
            return None;
        }
        if self.pending.contains(&address(remote)) {
            Some("…".into())
        } else if self.ready(remote) {
            None
        } else {
            Some(
                self.get(remote)
                    .unwrap_or_else(|| crate::i18n::unknown())
                    .to_owned(),
            )
        }
    }

    fn ready(&self, remote: SocketAddr) -> bool {
        let ip = address(remote);
        let host = ip.ip().to_canonical();
        !host.is_unspecified()
            && !host.is_loopback()
            && !self.pending.contains(&ip)
            && self
                .cache
                .get(&ip)
                .is_none_or(|e| e.expires <= Instant::now())
    }

    fn store(&mut self, ip: SocketAddr, name: Option<String>) {
        let now = Instant::now();
        self.pending.remove(&ip);
        if let Some(batch) = &mut self.batch {
            batch.remaining.remove(&ip);
            if batch.remaining.is_empty() {
                self.batch = None;
            }
        }
        if self.cache.len() >= 1024 {
            self.cache.retain(|_, entry| entry.expires > now);
            if let Some(oldest) = self
                .cache
                .iter()
                .min_by_key(|(_, e)| e.expires)
                .map(|(&ip, _)| ip)
            {
                self.cache.remove(&oldest);
            }
        }
        let ttl = if name.is_some() { 300 } else { 60 };
        self.cache.insert(
            ip,
            Entry {
                expires: now + Duration::from_secs(ttl),
                name,
            },
        );
    }
}

impl PortsView {
    /// The one-time request snapshots the filtered list, including offscreen
    /// rows. Queue the viewport first, even when scrolled into the middle.
    pub(super) fn resolve_all(&mut self, cx: &mut Context<Self>) {
        if self.names.progress().is_some() {
            return;
        }
        let table = self.table.read(cx);
        let visible = table.visible_range().rows();
        let list = table.delegate();
        let first = list.listed().skip(visible.start).take(visible.len());
        self.names
            .start(first.chain(list.listed()).filter_map(|row| row.remote()));
        self.show_column(Col::Hostname, true, cx);
        self.run_lookups(cx);
    }

    pub(super) fn cancel_resolution(&mut self, cx: &mut Context<Self>) {
        self.names.cancel();
        cx.notify();
    }

    /// Defer until the table delegate has finished drawing. Automatic
    /// resolution resumes after a bulk lookup and only covers visible rows.
    pub(super) fn visible_remote(view: &WeakEntity<Self>, remote: SocketAddr, cx: &mut App) {
        let Some(entity) = view.upgrade() else { return };
        if entity.read(cx).names.can_auto(remote) {
            let view = view.clone();
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.names.can_auto(remote) {
                        this.names.requests.push_back(address(remote));
                        this.run_lookups(cx);
                    }
                });
            });
        }
    }

    pub(super) fn resolve(&mut self, remote: SocketAddr, cx: &mut Context<Self>) {
        self.show_column(Col::Hostname, true, cx);
        let ip = address(remote);
        if self.names.ready(ip) && !self.names.requests.contains(&ip) {
            self.names.requests.push_back(ip);
            self.run_lookups(cx);
        }
    }

    fn run_lookups(&mut self, cx: &mut Context<Self>) {
        while let Some(ip) = self.names.next_lookup() {
            cx.spawn(async move |view, cx| {
                let name = cx.background_spawn(async move { hostname(ip) }).await;
                let _ = view.update(cx, |this, cx| {
                    this.names.store(ip, name);
                    this.run_lookups(cx);
                });
            })
            .detach();
        }

        // A burst of fast DNS replies needs just one pass over the table,
        // especially when the hostname column determines the sort order.
        if self.names.refresh_scheduled {
            return;
        }
        self.names.refresh_scheduled = true;
        cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            let _ = view.update(cx, |this, cx| {
                this.names.refresh_scheduled = false;
                this.table.update(cx, |table, cx| {
                    table.delegate_mut().update_items(Col::Hostname, |row| {
                        row.hostname = row.remote().and_then(|ip| this.names.display(ip));
                    });
                    cx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_links_exclude_local_and_special_addresses() {
        for address in [
            "0.0.0.0",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "100.64.0.1",
            "172.31.2.1",
            "169.254.2.3",
            "192.0.2.1",
            "198.18.0.1",
            "225.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "ff02::1",
            "::ffff:10.1.1.1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
        ] {
            assert!(ipinfo(address.parse().unwrap()).is_none(), "{address}");
        }
        for address in ["1.1.1.1", "2606:4700:4700::1111"] {
            assert_eq!(
                ipinfo(address.parse().unwrap()),
                Some(format!("https://ipinfo.io/{address}"))
            );
        }
    }

    fn remote(n: u8) -> SocketAddr {
        SocketAddr::from(([192, 0, 2, n], 443))
    }

    #[test]
    fn loopback_is_local_and_unspecified_addresses_never_reach_dns() {
        let mut names = Names {
            automatic: true,
            ..Default::default()
        };
        let local = ["127.0.0.2:80", "[::1]:443", "[::ffff:127.0.0.1]:1"];
        let empty = ["0.0.0.0:0", "[::]:0", "[::ffff:0.0.0.0]:0"];
        for endpoint in local {
            let ip = endpoint.parse().unwrap();
            assert_eq!(names.display(ip).as_deref(), Some("localhost"));
            assert!(!names.can_auto(ip));
        }
        for endpoint in empty {
            let ip = endpoint.parse().unwrap();
            assert_eq!(names.display(ip), None);
            assert!(!names.can_auto(ip));
        }
        names.start(local.into_iter().chain(empty).map(|s| s.parse().unwrap()));
        assert_eq!(names.progress(), None);
        assert_eq!(names.next_lookup(), None);
    }

    #[test]
    fn batch_prioritizes_visible_rows_and_skips_duplicates_and_cache_hits() {
        let mut names = Names::default();
        names.store(address(remote(1)), None);
        names.store(address(remote(2)), Some("cached.example".into()));
        let mut another_port = remote(3);
        another_port.set_port(80);
        let visible = [remote(4), another_port];
        names.start(visible.into_iter().chain((1..=7).map(remote)));
        assert!(!names.automatic);
        assert_eq!(names.progress(), Some((0, 5)));
        for n in [4, 3, 5, 6] {
            assert_eq!(names.next_lookup(), Some(address(remote(n))));
        }
        assert_eq!(names.next_lookup(), None);
        names.store(address(remote(4)), None);
        assert_eq!(names.progress(), Some((1, 5)));
        assert_eq!(names.next_lookup(), Some(address(remote(7))));
        for n in [3, 5, 6, 7] {
            names.store(address(remote(n)), Some("test.example".into()));
        }
        assert_eq!(names.progress(), None);
        assert_eq!(names.next_lookup(), None);
        assert_eq!(names.get(another_port), Some("test.example"));
    }

    #[test]
    fn cancel_discards_the_queue_and_restarting_reuses_running_calls() {
        let mut names = Names::default();
        names.start((1..=6).map(remote));
        let running = names.next_lookup().unwrap();
        names.cancel();
        assert_eq!(names.progress(), None);
        assert_eq!(names.next_lookup(), None);
        names.start((1..=2).map(remote));
        assert_eq!(names.progress(), Some((0, 2)));
        assert_eq!(names.next_lookup(), Some(address(remote(2))));
        assert_eq!(names.next_lookup(), None);
        names.store(running, Some("done.example".into()));
        assert_eq!(names.progress(), Some((1, 2)));
        names.cancel();
        names.store(address(remote(2)), None);
        assert_eq!(names.progress(), None);
        assert_eq!(names.get(remote(1)), Some("done.example"));
        assert!(!names.ready(remote(2)));
        assert!(names.ready(remote(3)));
    }

    #[test]
    fn individual_requests_share_the_limit_and_do_not_count_twice() {
        let mut names = Names::default();
        names.start((1..=6).map(remote));
        for _ in 0..4 {
            names.next_lookup().unwrap();
        }
        names.requests.push_back(address(remote(6)));
        assert_eq!(names.next_lookup(), None);
        names.store(address(remote(1)), None);
        assert_eq!(names.next_lookup(), Some(address(remote(6))));
        names.store(address(remote(6)), None);
        assert_eq!(names.next_lookup(), Some(address(remote(5))));
        assert_eq!(names.next_lookup(), None);
        assert_eq!(names.progress(), Some((2, 6)));
    }

    #[test]
    fn lookup_cache_shares_ports_and_remembers_misses() {
        let mut names = Names::default();
        let a = "192.0.2.1:80".parse().unwrap();
        let b = "192.0.2.1:443".parse().unwrap();
        assert!(!names.automatic);
        names.store(address(a), None);
        assert!(!names.ready(b));
        names.cache.get_mut(&address(a)).unwrap().expires = Instant::now();
        assert!(names.ready(b));
        names.store(address(b), Some("test.example".into()));
        assert_eq!(names.get(a), Some("test.example"));
    }
}

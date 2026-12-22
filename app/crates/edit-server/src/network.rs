//! The computer's own connection: the route its internet traffic takes, a VPN on it that has stopped carrying
//! anything, and the connections Edit keeps open over it.
//!
//! Dec 21, JJ's Mac: it woke at 20:01 with NordVPN still "connected" and nothing got through until 23:38: not Edit's
//! relay, Google, name lookups or NordVPN's own requests. Edit said each thing it was doing had failed, nine exports
//! ran for three minutes each into footage they couldn't read, and nothing named the VPN.
//!
//! - `watch` looks every 2 s at the route internet traffic takes (a UDP socket "connected" to a public address, which
//!   sends nothing) and whether its interface is a VPN's. A VPN beside it (Tailscale's own traffic) isn't on it.
//! - When the route changes, the Mac wakes or an outage ends, every kept connection is dropped (`renew`): one made over
//!   the old route takes requests and never answers them. A request under way on a dead one ends within a minute
//!   (`Line`'s pings), and one on a live one finishes.
//! - While Edit's relay can't be reached, two public addresses are asked too, with nothing about Edit or the person
//!   sent. Any answer means the internet works and the trouble is ours. None, twice, over a VPN: the page says so
//!   (`VPN_DEAD`) until something gets through or the VPN is off.
//! - `gone` is what an export of cloud footage asks before it starts: it waits (exports.rs) instead of failing.

use std::net::{IpAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use reqwest::{Client, ClientBuilder};
use serde_json::{json, Value};

use crate::outages::Destination;
use crate::{diag, App};

pub(crate) const VPN_DEAD: &str =
    "Your VPN is connected but nothing is getting through. Reconnect it.";
const NO_CONNECTION: &str = "Waiting for the connection";

const LOOK_EVERY: Duration = Duration::from_secs(2);
const RELAY_WITHIN: Duration = Duration::from_secs(3);
const ASK_WITHIN: Duration = Duration::from_secs(5);
/// Between asks once nothing gets through: the relay's own check (outages.rs) hears it come back sooner.
const ASK_AGAIN: Duration = Duration::from_secs(15);
/// Rounds with no answer before it's said.
const ROUNDS: u32 = 2;
/// Asked only whether they answer. HTTPS, so a café's sign-in page doesn't count as one.
const PUBLIC: [&str; 2] = [
    "https://www.gstatic.com/generate_204",
    "https://captive.apple.com/hotspot-detect.html",
];

// ── Kept connections ──

type Shape = fn(ClientBuilder) -> ClientBuilder;

/// An HTTP client whose kept connections can be dropped: whoever holds the old one finishes on it.
pub(crate) struct Line {
    shape: Shape,
    client: RwLock<Client>,
}

impl Line {
    pub(crate) fn new() -> Self {
        Self::shaped(|builder| builder).unwrap_or_else(|_| Self {
            shape: |builder| builder,
            client: RwLock::default(),
        })
    }

    pub(crate) fn shaped(shape: Shape) -> reqwest::Result<Self> {
        Ok(Self {
            shape,
            client: RwLock::new(Self::make(shape)?),
        })
    }

    /// The pings notice a connection that died with requests on it. Their time allows for a slow uplink, where a ping
    /// waits behind the megabytes already handed to the system.
    fn make(shape: Shape) -> reqwest::Result<Client> {
        shape(
            Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .http2_keep_alive_interval(Duration::from_secs(20))
                .http2_keep_alive_timeout(Duration::from_secs(40)),
        )
        .build()
    }

    pub(crate) fn client(&self) -> Client {
        self.client.read().clone()
    }

    /// Reads the system's certificates: off the async workers.
    fn renew(&self) {
        if let Ok(client) = Self::make(self.shape) {
            *self.client.write() = client;
        }
    }
}

/// Drops every kept connection: what's asked next makes its own.
pub(crate) async fn renew(app: &Arc<App>) {
    let app = Arc::clone(app);
    let _ = tokio::task::spawn_blocking(move || {
        for line in [
            &app.relay.line,
            &app.cloud.line,
            &app.blocks.line,
            &app.google.line,
        ] {
            line.renew();
        }
    })
    .await;
}

// ── The route ──

#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    address: IpAddr,
    interface: String,
}

impl Route {
    fn vpn(&self) -> bool {
        const VPNS: [&str; 11] = [
            "utun",
            "tun",
            "tap",
            "wg",
            "ppp",
            "ipsec",
            "nordlynx",
            "nordtun",
            "proton",
            "mullvad",
            "tailscale",
        ];
        VPNS.iter().any(|name| self.interface.starts_with(name))
    }

    fn said(route: Option<&Self>) -> String {
        match route {
            None => "no connection".to_owned(),
            Some(route) if route.vpn() => format!("{} (a VPN)", route.interface),
            Some(route) => route.interface.clone(),
        }
    }
}

/// The route internet traffic takes now. Connecting a UDP socket only picks it; nothing is sent.
fn route_now() -> Option<Route> {
    let from = |here: &str, there: &str| {
        let socket = UdpSocket::bind(here).ok()?;
        socket.connect(there).ok()?;
        Some(socket.local_addr().ok()?.ip())
    };
    let address = from("0.0.0.0:0", "1.1.1.1:443")
        .or_else(|| from("[::]:0", "[2606:4700:4700::1111]:443"))?;
    Some(Route {
        address,
        interface: interface_of(address).unwrap_or_default(),
    })
}

#[cfg(unix)]
fn interface_of(address: IpAddr) -> Option<String> {
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs writes the list's head to `first`; it's read only when it answered 0, and freed below.
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return None;
    }
    let mut found = None;
    let mut next = first;
    while !next.is_null() {
        // SAFETY: `next` is a node of the list getifaddrs made, which lives until freeifaddrs.
        let one = unsafe { &*next };
        next = one.ifa_next;
        if one.ifa_addr.is_null() || one.ifa_name.is_null() {
            continue;
        }
        // SAFETY: a node's address is a sockaddr of the family it says; its name is a C string.
        let (here, name) = unsafe {
            let here = match i32::from((*one.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let v4 = std::ptr::read_unaligned(one.ifa_addr.cast::<libc::sockaddr_in>());
                    IpAddr::from(v4.sin_addr.s_addr.to_ne_bytes())
                }
                libc::AF_INET6 => {
                    let v6 = std::ptr::read_unaligned(one.ifa_addr.cast::<libc::sockaddr_in6>());
                    IpAddr::from(v6.sin6_addr.s6_addr)
                }
                _ => continue,
            };
            (here, std::ffi::CStr::from_ptr(one.ifa_name))
        };
        if here == address {
            found = Some(name.to_string_lossy().into_owned());
            break;
        }
    }
    // SAFETY: `first` came from getifaddrs and nothing read from it is kept.
    unsafe { libc::freeifaddrs(first) };
    found
}

#[cfg(not(unix))]
fn interface_of(_address: IpAddr) -> Option<String> {
    None
}

// ── What gets through ──

/// What the page and a waiting export are told.
#[derive(Default)]
pub(crate) struct Network {
    vpn_dead: AtomicBool,
    /// Other addresses than `PUBLIC` to ask (tests).
    #[cfg(test)]
    asked: RwLock<Vec<String>>,
}

impl Network {
    /// Whether a VPN is on and nothing gets through it.
    pub(crate) fn vpn_dead(&self) -> bool {
        self.vpn_dead.load(Ordering::Relaxed)
    }

    pub(crate) fn event(&self) -> Value {
        json!({ "type": "network", "vpn_dead": self.vpn_dead() })
    }

    /// Why what needs the cloud waits.
    pub(crate) fn why(&self) -> &'static str {
        if self.vpn_dead() {
            VPN_DEAD
        } else {
            NO_CONNECTION
        }
    }

    /// The public addresses to ask; none beside a relay on this computer, which says nothing about the internet.
    fn public(&self, relay: &str) -> Vec<String> {
        #[cfg(test)]
        if !self.asked.read().is_empty() {
            return self.asked.read().clone();
        }
        if relay.starts_with("https://") {
            PUBLIC.map(str::to_owned).to_vec()
        } else {
            Vec::new()
        }
    }

    fn set(&self, app: &App, dead: bool) {
        if self.vpn_dead.swap(dead, Ordering::Relaxed) == dead {
            return;
        }
        if dead {
            diag::warn("network", "a VPN is connected but nothing gets through it");
        } else {
            diag::info(
                "network",
                "the VPN isn't in the way any more: something got through, or it's off",
            );
        }
        app.store.events.emit_value(&self.event());
    }
}

/// Whether `line` is one of `Network::why`'s.
pub(crate) fn says(line: &str) -> bool {
    line == VPN_DEAD || line == NO_CONNECTION
}

/// Whether any of `asked` answers at all, over connections of its own.
async fn answers(asked: &[String]) -> bool {
    let Ok(client) = Client::builder()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(ASK_WITHIN)
        .build()
    else {
        return true;
    };
    let asks = asked.iter().map(|url| client.get(url).send());
    futures_util::future::select_ok(asks).await.is_ok()
}

/// Whether Edit's cloud can't be reached now. Answers at once while requests get through; else asks until the relay
/// answers or its outage is declared, whose end wakes what waits (outages.rs).
pub(crate) async fn gone(app: &App) -> bool {
    loop {
        if app.relay.outages.down(Destination::Relay) {
            return true;
        }
        let reach = app.relay.reach();
        if reach.failed_at <= reach.answered_at || app.relay.health(RELAY_WITHIN).await.is_some() {
            return false;
        }
    }
}

/// Watches the computer's connection for as long as the server runs.
pub(crate) async fn watch(app: Weak<App>) {
    follow(app, route_now, LOOK_EVERY).await;
}

async fn follow(app: Weak<App>, route_of: impl Fn() -> Option<Route>, every: Duration) {
    let mut route = route_of();
    let mut unanswered = 0;
    let mut asked: Option<Instant> = None;
    loop {
        tokio::time::sleep(every).await;
        let Some(app) = app.upgrade() else { return };
        let now = route_of();
        let changed = now != route;
        if changed {
            diag::info(
                "network",
                &format!(
                    "the connection changed from {} to {}: kept connections dropped",
                    Route::said(route.as_ref()),
                    Route::said(now.as_ref())
                ),
            );
            route = now;
            (unanswered, asked) = (0, None);
            renew(&app).await;
        }
        let down = app.relay.outages.down(Destination::Relay);
        let reach = app.relay.reach();
        let through = if down {
            false
        } else if changed || reach.failed_at > reach.answered_at {
            app.relay.health(RELAY_WITHIN).await.is_some()
        } else {
            true
        };
        if changed && through {
            // What failed over the old route goes again now, not at the end of its wait.
            let jobs = app.jobs.shared();
            let _ =
                tokio::task::spawn_blocking(move || jobs.wake_passing("the network changed")).await;
        }
        let vpn = route.as_ref().is_some_and(Route::vpn);
        if through || !vpn {
            (unanswered, asked) = (0, None);
            app.network.set(&app, false);
            continue;
        }
        if unanswered >= ROUNDS && asked.is_some_and(|at| at.elapsed() < ASK_AGAIN) {
            continue;
        }
        let public = app.network.public(&app.relay.url());
        asked = Some(Instant::now());
        unanswered = if public.is_empty() || answers(&public).await {
            0
        } else {
            unanswered + 1
        };
        app.network.set(&app, unanswered >= ROUNDS);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    fn on(interface: &str) -> Option<Route> {
        Some(Route {
            address: IpAddr::from([10, 5, 0, 2]),
            interface: interface.to_owned(),
        })
    }

    /// Answers every request, a connection each, and counts the connections.
    async fn answering(at: &str) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind(at).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&count);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let mut request = [0; 2048];
                    while stream.read(&mut request).await.is_ok_and(|read| read > 0) {
                        let answer = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n";
                        if stream.write_all(answer).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (url, count)
    }

    /// An address nothing listens on.
    fn silent() -> String {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        held.local_addr().unwrap().to_string()
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        let waited = tokio::time::timeout(Duration::from_secs(20), async {
            while !check() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        assert!(waited.await.is_ok(), "never happened: {what}");
    }

    #[test]
    fn a_vpn_is_known_by_the_interface_internet_traffic_takes() {
        for name in ["utun4", "tun0", "wg0", "ppp0", "ipsec0", "nordlynx"] {
            assert!(on(name).unwrap().vpn(), "{name}");
        }
        for name in ["en0", "eth0", "wlan0", "wlp3s0", "enp5s0", "bridge0", ""] {
            assert!(!on(name).unwrap().vpn(), "{name}");
        }
        #[cfg(unix)]
        {
            let lo = interface_of(IpAddr::from([127, 0, 0, 1])).unwrap();
            assert!(lo.starts_with("lo"), "{lo}");
            assert_eq!(interface_of(IpAddr::from([203, 0, 113, 9])), None);
        }
    }

    #[test]
    fn a_wait_for_the_connection_is_woken_when_its_back() {
        use crate::failure::{kind_of, Failure, Kind};
        for why in [VPN_DEAD, NO_CONNECTION] {
            assert!(says(why));
            // A waiting job keeps only the words: `wake_passing` reads its kind from them.
            assert_eq!(kind_of(&Failure::new(why)), Kind::Passing);
        }
    }

    #[tokio::test]
    async fn dropped_connections_are_made_again() {
        let (url, count) = answering("127.0.0.1:0").await;
        let line = Line::new();
        for _ in 0..3 {
            line.client().get(&url).send().await.unwrap();
        }
        assert_eq!(count.load(Ordering::Relaxed), 1);
        line.renew();
        line.client().get(&url).send().await.unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dead_vpn_is_said_until_something_gets_through() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        crate::outages::attach(&app);
        let (relay, public) = (silent(), silent());
        app.relay.set_url(&format!("http://{relay}"));
        *app.network.asked.write() = vec![format!("http://{public}")];
        let mut heard = app.store.events.subscribe();
        let route = Arc::new(Mutex::new(on("utun4")));
        let watched = {
            let route = Arc::clone(&route);
            let weak = Arc::downgrade(&app);
            tokio::spawn(follow(
                weak,
                move || route.lock().clone(),
                Duration::from_millis(20),
            ))
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!app.network.vpn_dead(), "nothing has failed yet");
        assert!(!gone(&app).await);

        app.relay.note_unreachable("offline");
        until("the dead VPN is said", || app.network.vpn_dead()).await;
        assert_eq!(app.network.why(), VPN_DEAD);
        assert!(gone(&app).await);
        assert_eq!(
            heard.recv().await.unwrap().text,
            r#"{"type":"network","vpn_dead":true}"#
        );

        // Turned off: whatever is wrong now isn't the VPN's.
        *route.lock() = on("en0");
        until("the VPN is off", || !app.network.vpn_dead()).await;
        assert_eq!(app.network.why(), NO_CONNECTION);
        *route.lock() = on("utun4");
        until("the VPN is on and dead again", || app.network.vpn_dead()).await;

        let _relay = answering(&relay).await;
        until("the relay answers", || !app.network.vpn_dead()).await;
        assert!(!gone(&app).await);
        watched.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn our_own_outage_isnt_blamed_on_the_vpn() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        crate::outages::attach(&app);
        let (public, asked) = answering("127.0.0.1:0").await;
        app.relay.set_url(&format!("http://{}", silent()));
        *app.network.asked.write() = vec![format!("http://{}", silent()), public];
        app.relay.note_unreachable("offline");
        let every = Duration::from_millis(20);
        let watched = tokio::spawn(follow(Arc::downgrade(&app), || on("utun4"), every));
        until("the internet is asked", || {
            asked.load(Ordering::Relaxed) > 3
        })
        .await;
        assert!(!app.network.vpn_dead());
        assert!(gone(&app).await, "its footage still can't be read");
        watched.abort();
    }
}

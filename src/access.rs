//! Who can connect: one-time codes and the grants of clients. The Mac makes all secrets.
//! See "Access" in `spec/security.md`. No `Debug` for types with secrets.

use crate::config::random_secret;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long the code in a QR code is valid.
pub const CODE_LIFE: Duration = Duration::from_secs(30);
/// How long the code in a copied link is valid.
pub const LINK_LIFE: Duration = Duration::from_secs(600);
/// A client of one session can connect again in this time.
const SESSION_GRACE: u64 = 30;
const MAX_CODES: usize = 8;
/// Characters.
const MAX_NAME: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Life {
    #[default]
    Session,
    /// Seconds.
    For(u64),
    Long,
}

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

/// All time limits: the name for the CLI, the text for the window, and the value.
pub const LIVES: [(&str, &str, Life); 13] = [
    ("session", "For one session", Life::Session),
    ("5m", "For 5 minutes", Life::For(300)),
    ("15m", "For 15 minutes", Life::For(900)),
    ("30m", "For 30 minutes", Life::For(1800)),
    ("1h", "For 1 hour", Life::For(HOUR)),
    ("2h", "For 2 hours", Life::For(2 * HOUR)),
    ("4h", "For 4 hours", Life::For(4 * HOUR)),
    ("8h", "For 8 hours", Life::For(8 * HOUR)),
    ("12h", "For 12 hours", Life::For(12 * HOUR)),
    ("1d", "For 1 day", Life::For(DAY)),
    ("3d", "For 3 days", Life::For(3 * DAY)),
    ("1w", "For 1 week", Life::For(7 * DAY)),
    ("long", "Until revoked", Life::Long),
];

impl Life {
    pub fn name(self) -> &'static str {
        let found = LIVES.iter().find(|l| l.2 == self);
        found.expect("only values of the list are made").0
    }

    pub fn parse(text: &str) -> Option<Life> {
        LIVES.iter().find(|l| l.0 == text).map(|l| l.2)
    }
}

/// What a client shows in view mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shows {
    /// A new virtual display, beside the main display: 0 = right, 1 = left, 2 = above, 3 = below.
    New(u8),
    /// A copy of this display. 0 = the main display.
    Display(u32),
    /// The virtual display with this serial number.
    Desk(u32),
}

impl Default for Shows {
    fn default() -> Shows {
        Shows::Display(0)
    }
}

pub const SIDES: [&str; 4] = ["right", "left", "above", "below"];

impl Shows {
    /// `right`, `left`, `above`, `below`, `main`, the number of a display, or `v` and a serial number.
    pub fn name(self) -> String {
        match self {
            Shows::New(side) => SIDES[usize::from(side)].into(),
            Shows::Display(0) => "main".into(),
            Shows::Display(id) => id.to_string(),
            Shows::Desk(serial) => format!("v{serial}"),
        }
    }

    pub fn parse(text: &str) -> Option<Shows> {
        let side = SIDES.iter().position(|s| *s == text);
        match side {
            Some(side) => Some(Shows::New(side as u8)),
            None if text == "main" => Some(Shows::Display(0)),
            None => match text.strip_prefix('v') {
                Some(serial) => serial.parse().ok().map(Shows::Desk),
                None => text.parse().ok().map(Shows::Display),
            },
        }
    }
}

/// A virtual display that stays until somebody removes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Desk {
    /// macOS keeps the arrangement for each serial number.
    pub serial: u32,
    /// Points.
    pub w: u16,
    pub h: u16,
    pub fps: u8,
    pub hidpi: bool,
    /// Where a new one is, as in `SIDES`.
    pub side: u8,
    /// Its top left corner from that of the main display, after the user moved it.
    pub at: Option<(i32, i32)>,
    /// The grant whose screen gives the size. 0: the size stays.
    pub follows: u32,
    /// Empty: the default name.
    name: String,
}

impl Desk {
    /// A display with a new serial number, from `add_desk`.
    pub fn new((w, h, fps): Screen, hidpi: bool) -> Desk {
        Desk {
            serial: 0,
            w,
            h,
            fps,
            hidpi,
            side: 0,
            at: None,
            follows: 0,
            name: String::new(),
        }
    }

    pub fn name(&self) -> String {
        match self.name.as_str() {
            "" => format!("Virtual {}", self.serial),
            name => name.into(),
        }
    }
}

/// The width and height in points, and the frame rate.
pub type Screen = (u16, u16, u8);

/// macOS does not show a smaller display, or shows it blurred or at two times the size.
fn usable((w, h, fps): Screen) -> Screen {
    let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let k = (800.0 / w).max(600.0 / h).max(1.0);
    let side = |v: f64| ((v * k).round() as u16).min(4096) & !1;
    (side(w), side(h), fps)
}

/// When the access of a client ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Until {
    /// When it disconnects.
    Session,
    /// Unix time in seconds.
    At(u64),
    Revoked,
}

/// What a new client gets. The default is view only, for one session.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Invite {
    pub control: bool,
    pub life: Life,
}

#[derive(Clone)]
pub struct Grant {
    pub id: u32,
    pub secret: String,
    pub name: String,
    pub control: bool,
    pub life: Life,
    /// Unix time in seconds.
    pub expires: Option<u64>,
    pub shows: Shows,
    /// Immutable SHA-256 fingerprint of the client certificate for mTLS grants.
    pub mtls_fingerprint: Option<String>,
}

/// A client, for the window and the CLI. It has no secret.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub id: u32,
    pub name: String,
    pub control: bool,
    pub life: Life,
    /// Unix time in seconds.
    pub expires: Option<u64>,
    pub shows: Shows,
    pub connected: bool,
    pub mtls_fingerprint: Option<String>,
}

enum Target {
    New(Invite),
    /// The client continues in a different browser.
    Grant(u32),
}

struct Code {
    secret: String,
    target: Target,
    made: Instant,
    life: Duration,
}

#[derive(Default)]
struct State {
    grants: Vec<Grant>,
    codes: Vec<Code>,
    /// One entry for each connection.
    connected: Vec<u32>,
    next_id: u32,
    desks: Vec<Desk>,
    /// The last screen of each grant.
    screens: Vec<(u32, Screen)>,
}

impl State {
    /// Removes what is too old.
    fn clean(&mut self) {
        let now = now();
        self.grants.retain(|g| g.expires.is_none_or(|at| at > now));
        self.codes.retain(|c| c.made.elapsed() < c.life);
    }

    fn grant(&mut self, id: u32) -> Option<&mut Grant> {
        self.grants.iter_mut().find(|g| g.id == id)
    }

    /// Adds a number if a different grant has the name.
    fn unique_name(&self, id: u32, name: &str) -> String {
        let taken = |n: &str| self.grants.iter().any(|g| g.id != id && g.name == n);
        std::iter::once(name.to_string())
            .chain((2..).map(|i| format!("{name} {i}")))
            .find(|n| !taken(n))
            .expect("there is a free number")
    }

    fn screen(&self, id: u32) -> Option<Screen> {
        self.screens.iter().find(|s| s.0 == id).map(|s| s.1)
    }

    fn add_desk(&mut self, mut desk: Desk) -> u32 {
        desk.serial = (1..)
            .find(|n| self.desks.iter().all(|d| d.serial != *n))
            .expect("there is a free number");
        let serial = desk.serial;
        self.desks.push(desk);
        serial
    }

    fn desk(&mut self, serial: u32) -> Option<&mut Desk> {
        self.desks.iter_mut().find(|d| d.serial == serial)
    }

    /// Gives the displays that follow `id` the size of its screen.
    fn resize_followers(&mut self, id: u32) {
        let Some((w, h, fps)) = self.screen(id).map(usable) else {
            return;
        };
        for desk in self.desks.iter_mut().filter(|d| d.follows == id) {
            (desk.w, desk.h, desk.fps) = (w, h, fps);
            desk.hidpi = true;
        }
    }

    fn push_code(&mut self, secret: String, target: Target, life: Duration) {
        let made = Instant::now();
        self.codes.push(Code {
            secret,
            target,
            made,
            life,
        });
        if self.codes.len() > MAX_CODES {
            // A client cannot push out the codes of the Mac with its own.
            let own = |c: &Code| matches!(c.target, Target::Grant(_));
            let i = self.codes.iter().position(own).unwrap_or(0);
            self.codes.remove(i);
        }
    }
}

fn local(time: u64) -> libc::tm {
    let time = time as libc::time_t;
    // SAFETY: all zeros is a valid `tm`, and both pointers are valid for the call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut tm);
        tm
    }
}

/// `session_20261230_1100`, in local time.
fn default_name() -> String {
    let tm = local(now());
    format!(
        "session_{:04}{:02}{:02}_{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// `12-30 11:00`, in local time.
pub fn time_text(time: u64) -> String {
    let tm = local(time);
    format!(
        "{:02}-{:02} {:02}:{:02}",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

fn now() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |t| t.as_secs())
}

fn clean_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    name.trim().into()
}

#[derive(Clone, Default)]
pub struct Access(Arc<Mutex<State>>);

impl Access {
    fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.0.lock().unwrap();
        state.clean();
        state
    }

    /// Makes a one-time code for a new client.
    pub fn invite(&self, invite: Invite, life: Duration) -> String {
        let code = random_secret();
        self.state()
            .push_code(code.clone(), Target::New(invite), life);
        code
    }

    /// A code that a client made for itself. It gives no more rights than the client has.
    pub fn add_code(&self, id: u32, code: String) {
        self.state().push_code(code, Target::Grant(id), CODE_LIFE);
    }

    /// Finds the grant or the code whose secret passes `check`. A code is used up.
    pub fn login(&self, check: impl Fn(&str) -> bool) -> Option<(Grant, String)> {
        let mut state = self.state();
        if let Some(grant) = state.grants.iter().find(|g| check(&g.secret)) {
            return Some((grant.clone(), grant.secret.clone()));
        }
        let found = state.codes.iter().position(|c| check(&c.secret))?;
        let code = state.codes.remove(found);
        let grant = match code.target {
            Target::Grant(id) => state.grant(id)?.clone(),
            Target::New(invite) => {
                state.next_id += 1;
                let grant = Grant {
                    id: state.next_id,
                    secret: random_secret(),
                    name: state.unique_name(state.next_id, &default_name()),
                    shows: Shows::default(),
                    control: invite.control,
                    life: invite.life,
                    // A session grant gets a time when the connection ends.
                    expires: match invite.life {
                        Life::Session => Some(now() + SESSION_GRACE),
                        Life::For(seconds) => Some(now() + seconds),
                        Life::Long => None,
                    },
                    mtls_fingerprint: None,
                };
                state.grants.push(grant.clone());
                grant
            }
        };
        Some((grant, code.secret))
    }

    /// Finds or creates a persistent grant bound strictly to an immutable mTLS cert SHA-256 fingerprint.
    /// Starts in view-only mode; renaming the grant never breaks revocation or causes grant hijacking.
    pub fn login_mtls(&self, label: &str, fingerprint: &str) -> Grant {
        let mut state = self.state();
        if let Some(grant) = state
            .grants
            .iter()
            .find(|g| g.mtls_fingerprint.as_deref() == Some(fingerprint))
        {
            return grant.clone();
        }
        state.next_id += 1;
        let grant = Grant {
            id: state.next_id,
            secret: random_secret(),
            name: format!("mTLS: {label}"),
            shows: Shows::default(),
            control: false,
            life: Life::Long,
            expires: None,
            mtls_fingerprint: Some(fingerprint.to_string()),
        };
        state.grants.push(grant.clone());
        grant
    }

    pub fn get(&self, id: u32) -> Option<Grant> {
        self.state().grant(id).cloned()
    }

    pub fn joined(&self, id: u32) {
        let mut state = self.state();
        state.connected.push(id);
        if let Some(g) = state.grant(id).filter(|g| g.life == Life::Session) {
            g.expires = None;
        }
    }

    pub fn left(&self, id: u32) {
        let mut state = self.state();
        if let Some(i) = state.connected.iter().position(|&c| c == id) {
            state.connected.remove(i);
        }
        if state.connected.contains(&id) {
            return;
        }
        if let Some(g) = state.grant(id).filter(|g| g.life == Life::Session) {
            g.expires = Some(now() + SESSION_GRACE);
        }
    }

    /// All connections ended without `left`, because the session stopped.
    pub fn all_left(&self) {
        let connected = self.state().connected.clone();
        connected.into_iter().for_each(|id| self.left(id));
    }

    /// The user of the Mac can change the name.
    pub fn rename(&self, id: u32, name: &str) {
        let name = clean_name(name);
        if name.is_empty() {
            return;
        }
        let mut state = self.state();
        let unique = state.unique_name(id, &name);
        if let Some(grant) = state.grant(id) {
            grant.name = unique;
        }
    }

    pub fn set_shows(&self, id: u32, shows: Shows) {
        if let Some(grant) = self.state().grant(id) {
            grant.shows = shows;
        }
    }

    pub fn desks(&self) -> Vec<Desk> {
        self.state().desks.clone()
    }

    /// Returns the serial number. `desk.serial` is not used.
    pub fn add_desk(&self, desk: Desk) -> u32 {
        self.state().add_desk(desk)
    }

    /// The clients that showed it get a copy of the main display.
    pub fn remove_desk(&self, serial: u32) {
        let mut state = self.state();
        state.desks.retain(|d| d.serial != serial);
        for grant in &mut state.grants {
            if grant.shows == Shows::Desk(serial) {
                grant.shows = Shows::Display(0);
            }
        }
    }

    /// `id` 0: the size stays.
    pub fn set_follows(&self, serial: u32, id: u32) {
        let mut state = self.state();
        if let Some(desk) = state.desks.iter_mut().find(|d| d.serial == serial) {
            desk.follows = id;
            state.resize_followers(id);
        }
    }

    /// The screen of a client. The displays that follow it get its size.
    pub fn set_screen(&self, id: u32, screen: Screen) {
        let mut state = self.state();
        state.screens.retain(|s| s.0 != id);
        state.screens.push((id, screen));
        state.resize_followers(id);
    }

    /// The controller gives the display the size of its screen, and the display then follows it.
    pub fn take_desk(&self, serial: u32, id: u32, screen: Screen) {
        self.set_screen(id, screen);
        self.set_follows(serial, id);
    }

    /// Makes the display of a client that must get a new one. Does nothing before `set_screen`.
    /// It uses the one that already follows the client, or one whose client is gone.
    pub fn new_desk(&self, id: u32) {
        let mut state = self.state();
        let Some(Shows::New(side)) = state.grant(id).map(|g| g.shows) else {
            return;
        };
        let Some((w, h, fps)) = state.screen(id).map(usable) else {
            return;
        };
        let gone = |d: &Desk| d.follows != 0 && state.grants.iter().all(|g| g.id != d.follows);
        let old = (state.desks.iter().position(|d| d.follows == id))
            .or_else(|| state.desks.iter().position(gone));
        let desk = Desk {
            side,
            follows: id,
            ..Desk::new((w, h, fps), true)
        };
        let serial = match old {
            Some(i) => {
                let Desk { serial, name, .. } = state.desks[i].clone();
                state.desks[i] = Desk {
                    serial,
                    name,
                    ..desk
                };
                serial
            }
            None => state.add_desk(desk),
        };
        if let Some(grant) = state.grant(id) {
            grant.shows = Shows::Desk(serial);
        }
    }

    /// A time that is not in the future removes the client. So does `Session` if it is not connected.
    pub fn set_until(&self, id: u32, until: Until) {
        let mut state = self.state();
        let connected = state.connected.contains(&id);
        let (life, expires) = match until {
            Until::Session if connected => (Life::Session, None),
            Until::At(at) if at > now() => (Life::For(at - now()), Some(at)),
            Until::Revoked => (Life::Long, None),
            Until::Session | Until::At(_) => {
                drop(state);
                return self.revoke(id);
            }
        };
        if let Some(grant) = state.grant(id) {
            (grant.life, grant.expires) = (life, expires);
        }
    }

    /// An empty name gives the default name.
    pub fn rename_desk(&self, serial: u32, name: &str) {
        let name = clean_name(name);
        if let Some(desk) = self.state().desk(serial) {
            desk.name = name;
        }
    }

    /// Where the user of the Mac put a virtual display.
    pub fn set_at(&self, serial: u32, at: (i32, i32)) {
        let mut state = self.state();
        if let Some(desk) = state.desks.iter_mut().find(|d| d.serial == serial) {
            desk.at = Some(at);
        }
    }

    pub fn revoke(&self, id: u32) {
        let mut state = self.state();
        state.grants.retain(|g| g.id != id);
        state
            .codes
            .retain(|c| !matches!(c.target, Target::Grant(g) if g == id));
    }

    pub fn set_control(&self, id: u32, control: bool) {
        if let Some(grant) = self.state().grant(id) {
            grant.control = control;
        }
    }

    pub fn clients(&self) -> Vec<Client> {
        let state = self.state();
        let client = |g: &Grant| Client {
            id: g.id,
            name: g.name.clone(),
            control: g.control,
            life: g.life,
            expires: g.expires,
            shows: g.shows,
            connected: state.connected.contains(&g.id),
            mtls_fingerprint: g.mtls_fingerprint.clone(),
        };
        state.grants.iter().map(client).collect()
    }

    /// The grants and displays that stay after the app quits, one in each line. Contains secrets.
    pub fn save(&self) -> String {
        let state = self.state();
        let lines = state.grants.iter().filter(|g| g.life != Life::Session);
        let desks = state.desks.iter().map(|d| {
            let (hidpi, fps) = (u8::from(d.hidpi), d.fps);
            let (serial, w, h) = (d.serial, d.w, d.h);
            let at =
                d.at.map_or_else(String::new, |(x, y)| format!("\t{x}\t{y}"));
            format!(
                "display\t{serial}\t{w}\t{h}\t{fps}\t{hidpi}\t{}\t{}{at}\n",
                d.side, d.follows
            )
        });
        let names = state.desks.iter().filter(|d| !d.name.is_empty());
        let names = names.map(|d| format!("display-name\t{}\t{}\n", d.serial, d.name));
        let mtls_lines = state.grants.iter().filter_map(|g| {
            g.mtls_fingerprint
                .as_ref()
                .map(|fp| format!("mtls\t{}\t{fp}\n", g.id))
        });
        lines
            .map(|g| {
                format!(
                    // The 0 was a setting of each grant. Saved lines keep their shape.
                    "{}\t{}\t{}\t0\t{}\t{}\t{}\t{}\n",
                    g.id,
                    g.secret,
                    u8::from(g.control),
                    g.life.name(),
                    g.expires.unwrap_or(0),
                    g.shows.name(),
                    g.name,
                )
            })
            .chain(desks)
            .chain(names)
            .chain(mtls_lines)
            .collect()
    }

    pub fn load(text: &str) -> Access {
        let parse = |line: &str| {
            let mut parts = line.splitn(8, '\t');
            let mut part = || parts.next();
            Some(Grant {
                id: part()?.parse().ok()?,
                secret: part()?.into(),
                control: part()? == "1",
                life: {
                    part()?;
                    Life::parse(part()?)?
                },
                expires: Some(part()?.parse().ok()?).filter(|&at| at > 0),
                shows: Shows::parse(part()?)?,
                name: part()?.into(),
                mtls_fingerprint: None,
            })
        };
        let mut grants: Vec<Grant> = text.lines().filter_map(parse).collect();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("mtls\t") {
                if let Some((id_s, fp)) = rest.split_once('\t') {
                    if let Ok(id) = id_s.parse::<u32>() {
                        if let Some(g) = grants.iter_mut().find(|g| g.id == id) {
                            g.mtls_fingerprint = Some(fp.to_string());
                        }
                    }
                }
            }
        }
        let desk = |line: &str| {
            let mut parts = line.strip_prefix("display\t")?.split('\t');
            let mut number = || parts.next()?.parse::<i64>().ok();
            let desk = Desk {
                serial: number()?.try_into().ok()?,
                w: number()?.try_into().ok()?,
                h: number()?.try_into().ok()?,
                fps: number()?.try_into().ok()?,
                hidpi: number()? == 1,
                side: (number()?.try_into().unwrap_or(0)).min(SIDES.len() as u8 - 1),
                follows: number()?.try_into().ok()?,
                at: None,
                name: String::new(),
            };
            let at = number().zip(number());
            let at = at.and_then(|(x, y)| Some((x.try_into().ok()?, y.try_into().ok()?)));
            Some(Desk { at, ..desk })
        };
        let mut desks: Vec<Desk> = text.lines().filter_map(desk).collect();
        let names = text
            .lines()
            .filter_map(|l| l.strip_prefix("display-name\t")?.split_once('\t'));
        for (serial, name) in names {
            let serial = serial.parse().ok();
            for desk in desks.iter_mut().filter(|d| Some(d.serial) == serial) {
                desk.name = name.into();
            }
        }
        // A display can follow a grant that is gone. A new grant must not get that number.
        let next_id = (grants.iter().map(|g| g.id))
            .chain(desks.iter().map(|d| d.follows))
            .max()
            .unwrap_or(0);
        Access(Arc::new(Mutex::new(State {
            grants,
            desks,
            next_id,
            ..State::default()
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_access_can_change() {
        let access = Access::default();
        let code = access.invite(Invite::default(), CODE_LIFE);
        let id = access.login(|s| s == code).unwrap().0.id;
        let at = now() + 100;
        access.set_until(id, Until::At(at));
        assert_eq!(access.get(id).unwrap().expires, Some(at));
        access.set_until(id, Until::Revoked);
        assert_eq!(access.get(id).unwrap().expires, None);
        access.joined(id);
        access.set_until(id, Until::Session);
        assert_eq!(access.get(id).unwrap().life, Life::Session);
        access.set_until(id, Until::At(now()));
        assert!(access.get(id).is_none());
    }

    #[test]
    fn displays_stay_and_follow_a_screen() {
        let access = Access::default();
        let login = |invite| {
            let code = access.invite(invite, CODE_LIFE);
            access.login(|s| s == code).unwrap().0.id
        };
        let (first, second) = (login(Invite::default()), login(Invite::default()));
        assert_eq!(access.get(first).unwrap().shows, Shows::Display(0));
        access.set_shows(first, Shows::New(0));
        access.new_desk(first);
        assert!(access.desks().is_empty(), "the screen is not known");

        // A small screen gets a display of a usable size.
        access.set_screen(first, (590, 388, 60));
        access.new_desk(first);
        let desk = access.desks()[0].clone();
        assert_eq!((desk.w, desk.h, desk.follows), (912, 600, first));
        assert_eq!(access.get(first).unwrap().shows, Shows::Desk(desk.serial));
        access.set_screen(first, (1180, 776, 60));
        assert_eq!(access.desks()[0].w, 1180);

        // The controller takes the size, and the display then follows it.
        access.take_desk(desk.serial, second, (1000, 700, 30));
        let taken = access.desks()[0].clone();
        assert_eq!((taken.w, taken.h, taken.follows), (1000, 700, second));
        access.set_screen(first, (1180, 776, 60));
        assert_eq!(access.desks()[0], taken.clone());

        // It stays without its client, and a new client uses it.
        access.revoke(second);
        assert_eq!(access.desks(), std::slice::from_ref(&taken));
        let third = login(Invite::default());
        access.set_screen(third, (900, 700, 60));
        access.set_shows(third, Shows::New(0));
        access.new_desk(third);
        assert_eq!(access.desks().len(), 1);
        assert_eq!(access.desks()[0].follows, third);

        access.set_at(desk.serial, (-1180, 20));
        access.rename_desk(desk.serial, " Left iPad\n");
        assert_eq!(access.desks()[0].name(), "Left iPad");
        assert_eq!(Access::load(&access.save()).desks(), access.desks());
        access.remove_desk(desk.serial);
        assert!(access.desks().is_empty());
        assert_eq!(access.get(third).unwrap().shows, Shows::Display(0));
    }

    fn join(access: &Access, invite: Invite) -> Grant {
        let code = access.invite(invite, CODE_LIFE);
        access.login(|s| s == code).unwrap().0
    }

    #[test]
    fn a_code_works_once_and_gives_a_new_secret() {
        let access = Access::default();
        let code = access.invite(Invite::default(), CODE_LIFE);
        let (grant, used) = access.login(|s| s == code).unwrap();
        assert_eq!(used, code);
        assert!(!grant.control && grant.secret != code);
        assert!(access.login(|s| s == code).is_none());
        assert!(access.login(|s| s == grant.secret).is_some());
        let old = access.invite(Invite::default(), Duration::ZERO);
        assert!(access.login(|s| s == old).is_none());
    }

    #[test]
    fn a_session_grant_ends_and_a_revoked_one_too() {
        let access = Access::default();
        let grant = join(&access, Invite::default());
        access.joined(grant.id);
        assert_eq!(access.get(grant.id).unwrap().expires, None);
        access.left(grant.id);
        assert!(access.get(grant.id).unwrap().expires.is_some());
        access.state().grants[0].expires = Some(1);
        assert!(access.login(|s| s == grant.secret).is_none());

        let grant = join(&access, Invite::default());
        access.add_code(grant.id, "own".into());
        access.revoke(grant.id);
        assert!(access.login(|s| s == grant.secret || s == "own").is_none());
    }

    #[test]
    fn saves_only_grants_that_stay() {
        let access = Access::default();
        join(&access, Invite::default());
        let long = Invite {
            control: true,
            life: Life::Long,
        };
        let grant = join(&access, long);
        access.rename(grant.id, "Safari\ton iPhone");
        access.set_shows(grant.id, Shows::Display(5));
        let loaded = Access::load(&access.save());
        let clients = loaded.clients();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].name, "Safarion iPhone");
        assert_eq!(clients[0].shows, Shows::Display(5));
        assert!(clients[0].control && loaded.login(|s| s == grant.secret).is_some());
        // New ids do not repeat.
        assert!(join(&loaded, Invite::default()).id > grant.id);
    }

    #[test]
    fn names_have_the_time_and_are_unique() {
        let access = Access::default();
        let [a, b] = [(), ()].map(|()| join(&access, Invite::default()));
        assert_eq!(a.name.len(), "session_20261230_1100".len());
        assert!(a.name.starts_with("session_") && a.name != b.name);
        access.rename(a.id, "Mac");
        access.rename(b.id, "Mac");
        access.rename(b.id, "  ");
        assert_eq!(access.get(b.id).unwrap().name, "Mac 2");
    }

    #[test]
    fn time_limits_and_displays_have_names() {
        for (name, _, life) in LIVES {
            assert_eq!((Life::parse(name), life.name()), (Some(life), name));
        }
        for text in ["right", "below", "main", "7"] {
            assert_eq!(Shows::parse(text).unwrap().name(), text);
        }
        assert_eq!(Shows::parse("behind"), None);
    }
}

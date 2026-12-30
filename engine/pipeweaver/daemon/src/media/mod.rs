//! Mixyard: the play and skip buttons on a headset or speaker act on the players heard there, not on
//! whatever the desktop takes for the current player.
//!
//! Off for every output until the user switches it on (`PhysicalTargetDevice::media_keys`); while it
//! is off everywhere nothing here opens an input device or the session bus. It runs beside the
//! audio engine and only reads the daemon's status: [`heard`] says which player is heard where,
//! [`buttons`] gets the presses, [`players`] knows the players and [`decide`] what a press does.

mod buttons;
mod decide;
mod heard;
mod players;

use crate::handler::primary_worker::last_status;
use crate::servers::http_server::{PatchEvent, next_event};
use crate::stop::Stop;
use buttons::{Dirs, Grabbed, Input, Watch};
use decide::{Button, Heard, Paused, Playback, decide};
use heard::Seen;
use log::{debug, warn};
use pipeweaver_ipc::commands::{ButtonState, DaemonStatus, MediaKeysState, MediaPlayer};
use pipeweaver_profile::{MediaKeys, PhysicalTargetDevice};
use pipeweaver_shared::{DeviceHardware, DeviceType};
use players::Player;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};
use ulid::Ulid;
use zbus::Connection;

/// What the status says about each output whose buttons Mixyard was asked to handle.
pub type Report = HashMap<Ulid, MediaKeysState>;

/// The least time between two looks at the status: a dragged fader changes it many times a second.
/// A press looks at once.
const REFRESH: Duration = Duration::from_millis(100);
/// How long a player that plays may be without a stream, at its start and its end. After that it is
/// not known where it is heard: it plays without sound, or where Mixyard cannot see it.
const WITHOUT_STREAM: Duration = Duration::from_secs(2);
/// How long to wait before the session bus is tried again.
const RETRY: Duration = Duration::from_secs(10);

enum Event {
    /// A key of this input device; none if it is not a button Mixyard handles.
    Pressed(PathBuf, Option<Button>),
    /// An input device came or went.
    InputsChanged,
    /// The session bus, or none if it cannot be reached.
    Bus(Option<Connection>),
    Player(Player),
    PlayerGone(String),
}

/// A device of an output: the strip, and the device's place in its list.
type Output = (Ulid, usize);

struct Tracked {
    player: Player,
    /// Its streams while they last ran.
    seen: Vec<Seen>,
    /// Since when it has said that it plays, without a stream.
    without: Option<Instant>,
    /// See [`Heard`].
    started: u64,
    played: u64,
}

impl Tracked {
    /// Takes the streams it has now, if any. A paused player keeps those it had.
    fn place(&mut self, streams: Option<Vec<Seen>>, now: Instant) {
        if let Some(streams) = streams {
            self.seen = streams;
            self.without = None;
        } else if self.player.state.playback != Playback::Playing {
            self.without = None;
        } else if now - *self.without.get_or_insert(now) >= WITHOUT_STREAM {
            self.seen.clear();
        }
    }

    /// When its streams are to be forgotten, if it stays without one.
    fn forget_at(&self) -> Option<Instant> {
        let without = self.without.filter(|_| !self.seen.is_empty())?;
        Some(without + WITHOUT_STREAM)
    }
}

pub async fn run(
    mut stop: Stop,
    mut changes: broadcast::Receiver<PatchEvent>,
    mut alive: watch::Receiver<bool>,
    report: watch::Sender<Report>,
) {
    let mut service = Service::new(report);
    let mut last = Instant::now();
    let mut next = Some(last);
    loop {
        let soon = |next: Option<Instant>| {
            let soon = (last + REFRESH).max(Instant::now());
            Some(next.map_or(soon, |next| next.min(soon)))
        };
        tokio::select! {
            () = stop.recv() => break,
            () = sleep_until(next.unwrap_or(last)), if next.is_some() => {
                let status = alive.borrow().then(last_status);
                last = Instant::now();
                next = service.refresh(status.as_ref());
            }
            Some(_) = next_event(&mut changes) => next = soon(next),
            // The first status of an engine that started is no change.
            Ok(()) = alive.changed() => next = Some(Instant::now()),
            Some(event) = service.events.recv() => {
                if let Event::Pressed(input, button) = event {
                    let status = alive.borrow().then(last_status);
                    service.refresh(status.as_ref());
                    if let Some(status) = status {
                        service.pressed(&status, &input, button);
                    }
                } else {
                    service.note(event);
                }
                next = soon(next);
            }
            more = changed(&service.watch) => {
                if !more {
                    service.watch = None;
                }
                service.inputs = None;
                next = soon(next);
            }
        }
    }
    // Gives every device back.
    drop(service);
}

async fn changed(watch: &Option<Watch>) -> bool {
    match watch {
        Some(watch) => watch.changed().await,
        None => std::future::pending().await,
    }
}

struct Service {
    dirs: Dirs,
    report: watch::Sender<Report>,
    events: mpsc::Receiver<Event>,
    sender: mpsc::Sender<Event>,

    watch: Option<Watch>,
    /// The input devices there are; none if they are to be looked at again.
    inputs: Option<Vec<Input>>,
    /// The devices Mixyard has, by their place in sysfs, and for which output.
    grabbed: HashMap<PathBuf, (Output, Grabbed)>,
    /// Those it gave back because they sent other keys too.
    given_up: HashSet<PathBuf>,

    watcher: Option<JoinHandle<()>>,
    tried: Option<Instant>,
    bus: Option<Connection>,
    players: BTreeMap<String, Tracked>,
    paused: HashMap<Ulid, Paused>,
    /// Counts what happens to players.
    now: u64,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.rest();
    }
}

fn outputs(status: &DaemonStatus) -> impl Iterator<Item = &PhysicalTargetDevice> {
    (status.audio.profile.devices.targets.physical_devices.iter())
        .filter(|output| output.media_keys != MediaKeys::Off)
}

impl Service {
    fn new(report: watch::Sender<Report>) -> Self {
        let (sender, events) = mpsc::channel(64);
        Self {
            dirs: Dirs::system(),
            report,
            events,
            sender,
            watch: None,
            inputs: None,
            grabbed: HashMap::new(),
            given_up: HashSet::new(),
            watcher: None,
            tried: None,
            bus: None,
            players: BTreeMap::new(),
            paused: HashMap::new(),
            now: 0,
        }
    }

    /// Nothing is asked of Mixyard: let go of everything.
    fn rest(&mut self) {
        self.grabbed.clear();
        self.given_up.clear();
        self.watch = None;
        self.inputs = None;
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.tried = None;
        self.bus = None;
        self.players.clear();
        self.paused.clear();
    }

    fn tell(&self, report: Report) {
        self.report.send_if_modified(|last| {
            let changed = *last != report;
            *last = report;
            changed
        });
    }

    /// Brings what Mixyard holds in line with the status, which is none while the audio engine is
    /// down. When it should be called again although nothing changes.
    fn refresh(&mut self, status: Option<&DaemonStatus>) -> Option<Instant> {
        let Some(status) = status else {
            // The desktop gets the buttons until the engine is back.
            self.grabbed.clear();
            self.tell(Report::new());
            return None;
        };
        if outputs(status).next().is_none() {
            self.rest();
            self.tell(Report::new());
            return None;
        }
        self.paused
            .retain(|id, _| outputs(status).any(|o| o.description.id == *id));
        if self.watch.is_none() {
            self.watch = Watch::new(&self.dirs)
                .inspect_err(|e| debug!("[Media] Cannot watch for input devices: {e}"))
                .ok();
        }
        self.connect();
        self.place(status);
        let mut buttons = match self.bus {
            Some(_) => self.take_buttons(status),
            // Without players the desktop makes more of them.
            None => {
                self.grabbed.clear();
                HashMap::new()
            }
        };
        let unplaced = self.players.values().filter(|tracked| {
            tracked.player.state.playback == Playback::Playing && tracked.seen.is_empty()
        });
        let unplaced: Vec<_> = unplaced
            .map(|tracked| tracked.player.name.clone())
            .collect();
        let report = outputs(status).map(|output| {
            let heard = (self.players.values()).filter(|tracked| {
                (0..output.attached_devices.len()).any(|i| acts_on(status, output, i, tracked))
            });
            let players = heard.map(|tracked| MediaPlayer {
                name: tracked.player.name.clone(),
                playing: tracked.player.state.playback == Playback::Playing,
            });
            let state = MediaKeysState {
                buttons: buttons.remove(&output.description.id).unwrap_or_default(),
                players: players.collect(),
                unplaced: unplaced.clone(),
                no_session_bus: self.bus.is_none(),
            };
            (output.description.id, state)
        });
        let report: Report = report.collect();
        let busy = (report.values()).any(|state| state.buttons.contains(&ButtonState::Busy));
        self.tell(report);
        // Nobody tells when the bus is back, or when another program lets go of the buttons.
        let retry = (self.watcher.is_none() || busy).then(|| Instant::now() + RETRY);
        let forget = self.players.values().filter_map(Tracked::forget_at);
        forget.chain(retry).min()
    }

    fn connect(&mut self) {
        let waited = self.tried.is_none_or(|tried| tried.elapsed() >= RETRY);
        if self.watcher.is_none() && waited {
            self.tried = Some(Instant::now());
            self.watcher = Some(tokio::spawn(players::watch(self.sender.clone())));
        }
    }

    /// Notes where the players' streams go. One without a stream keeps its last.
    fn place(&mut self, status: &DaemonStatus) {
        let processes: Vec<_> = (self.players.iter())
            .filter_map(|(id, tracked)| Some((id.clone(), tracked.player.process?)))
            .collect();
        let streams = heard::streams(status);
        let mut owners = heard::owners(&streams, &processes, heard::parent);
        for (id, tracked) in &mut self.players {
            tracked.place(owners.remove(id), Instant::now());
        }
    }

    /// Takes the buttons of the attached devices and gives back all others. How each device of
    /// each output fares.
    fn take_buttons(&mut self, status: &DaemonStatus) -> HashMap<Ulid, Vec<ButtonState>> {
        self.grabbed.retain(|_, (_, grabbed)| !grabbed.ended());
        let inputs = (self.inputs.take()).unwrap_or_else(|| buttons::inputs(&self.dirs));
        let devices = &status.audio.devices[DeviceType::Target];
        let mut wanted: HashMap<PathBuf, (Output, &Input)> = HashMap::new();
        let mut states = HashMap::new();
        for output in outputs(status) {
            let mut find = |index: usize, name: Option<&String>| {
                let mut same = (devices.iter())
                    .filter(|d| name.is_some() && d.name.as_ref() == name && d.is_usable);
                let device = same.next().ok_or(ButtonState::NotConnected)?;
                if same.next().is_some() {
                    return Err(ButtonState::Ambiguous);
                }
                let others: Vec<&DeviceHardware> = devices.iter().map(|d| &d.hardware).collect();
                let input = buttons::find(&self.dirs, &device.hardware, &others, &inputs)?;
                if self.given_up.contains(&input.path) {
                    return Err(ButtonState::OtherKeys);
                }
                if wanted.contains_key(&input.path) {
                    return Err(ButtonState::Shared);
                }
                let place = (output.description.id, index);
                wanted.insert(input.path.clone(), (place, input));
                Ok(input.path.clone())
            };
            let found: Vec<_> = (output.attached_devices.iter().enumerate())
                .map(|(index, device)| find(index, device.name.as_ref()))
                .collect();
            states.insert(output.description.id, found);
        }
        self.grabbed.retain(|path, _| wanted.contains_key(path));
        let mut failed = HashMap::new();
        for (path, (output, input)) in wanted {
            if let Some((place, _)) = self.grabbed.get_mut(&path) {
                *place = output;
                continue;
            }
            match Grabbed::new(&self.dirs, input, self.sender.clone()) {
                Ok(grabbed) => {
                    debug!("[Media] Taking the buttons at {}", path.display());
                    self.grabbed.insert(path, (output, grabbed));
                }
                Err(state) => {
                    failed.insert(path, state);
                }
            }
        }
        // Without the watch nobody tells when they change.
        self.inputs = self.watch.is_some().then_some(inputs);
        let state = |found: Result<PathBuf, ButtonState>| match found {
            Ok(path) => failed.get(&path).copied().unwrap_or(ButtonState::Active),
            Err(state) => state,
        };
        (states.into_iter())
            .map(|(id, found)| (id, found.into_iter().map(state).collect()))
            .collect()
    }

    fn note(&mut self, event: Event) {
        match event {
            Event::Pressed(..) => {}
            Event::InputsChanged => self.inputs = None,
            // From a watcher that was stopped meanwhile.
            _ if self.watcher.is_none() => {}
            Event::Bus(Some(bus)) => self.bus = Some(bus),
            Event::Bus(None) => {
                self.bus = None;
                self.watcher = None;
                self.players.clear();
            }
            Event::PlayerGone(id) => {
                self.players.remove(&id);
            }
            Event::Player(player) => {
                let known = (self.players.remove(&player.id))
                    .filter(|tracked| tracked.player.owner == player.owner);
                let mut tracked = known.unwrap_or_else(|| Tracked {
                    player: Player {
                        state: Default::default(),
                        ..player.clone()
                    },
                    seen: vec![],
                    without: None,
                    started: 0,
                    played: 0,
                });
                let was = tracked.player.state.playback == Playback::Playing;
                let is = player.state.playback == Playback::Playing;
                if was != is {
                    self.now += 1;
                    tracked.played = self.now;
                    if is {
                        tracked.started = self.now;
                    }
                }
                tracked.player = player;
                self.players.insert(tracked.player.id.clone(), tracked);
            }
        }
    }

    fn pressed(&mut self, status: &DaemonStatus, input: &PathBuf, button: Option<Button>) {
        // It may have been given back since the press.
        let Some(&((id, index), _)) = self.grabbed.get(input) else {
            return;
        };
        let Some(output) = outputs(status).find(|output| output.description.id == id) else {
            return;
        };
        let name = &output.description.name;
        let Some(button) = button else {
            warn!(
                "[Media] The device of {name} has other keys than play and skip buttons: its \
                 buttons go to the desktop again, or those keys would do nothing"
            );
            self.grabbed.remove(input);
            self.given_up.insert(input.clone());
            return;
        };
        let heard: Vec<_> = (self.players.iter())
            .filter(|(_, tracked)| acts_on(status, output, index, tracked))
            .map(|(id, tracked)| Heard {
                id,
                state: &tracked.player.state,
                started: tracked.started,
                played: tracked.played,
            })
            .collect();
        let primary = matches!(output.media_keys, MediaKeys::Primary { .. });
        let paused = self.paused.entry(id).or_default();
        let asked = decide(button, &heard, primary, paused, self.now);
        debug!("[Media] {button:?} on {name}: {asked:?}");
        let Some(bus) = &self.bus else { return };
        for (id, action) in asked {
            let (bus, owner) = (bus.clone(), self.players[&id].player.owner.clone());
            tokio::spawn(async move {
                if let Err(e) = players::ask(&bus, &owner, action).await {
                    warn!("[Media] {id} did not take {}: {e:#}", action.method());
                }
            });
        }
    }
}

/// Whether the buttons of the output's `index`th device act on the player: it is heard there, and
/// it is the primary one if the user chose one.
fn acts_on(
    status: &DaemonStatus,
    output: &PhysicalTargetDevice,
    index: usize,
    tracked: &Tracked,
) -> bool {
    let chosen = |seen: &Seen| match &output.media_keys {
        MediaKeys::Off => false,
        MediaKeys::Heard => true,
        MediaKeys::Primary { process, name } => seen.process == *process && seen.name == *name,
    };
    (tracked.seen.iter()).any(|seen| chosen(seen) && seen.heard_on(status, output, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_player_that_does_not_play_keeps_its_streams() {
        let mut status = heard::tests::status();
        let to = heard::tests::channel(&status, 0);
        heard::tests::play(&mut status, "music", 7, Some(to));
        let streams = heard::streams(&status).remove(&7).unwrap();
        let mut player = Tracked {
            player: Player {
                id: "music".into(),
                owner: ":1.7".into(),
                name: "Music".into(),
                process: Some(7),
                state: Default::default(),
            },
            seen: vec![],
            without: None,
            started: 0,
            played: 0,
        };
        let start = Instant::now();
        player.place(Some(streams.clone()), start);
        player.player.state.playback = Playback::Paused;
        player.place(None, start + 9 * WITHOUT_STREAM);
        assert_eq!(player.seen, streams, "paused");
        assert_eq!(player.forget_at(), None);
        // It plays again, and its stream comes a moment later, or never.
        player.player.state.playback = Playback::Playing;
        let again = start + 10 * WITHOUT_STREAM;
        player.place(None, again);
        player.place(None, again + WITHOUT_STREAM / 2);
        assert_eq!(player.seen, streams);
        // Looked at again right then, not at the next retry.
        assert_eq!(player.forget_at(), Some(again + WITHOUT_STREAM));
        player.place(None, again + WITHOUT_STREAM);
        assert!(player.seen.is_empty(), "nobody knows where it plays");
        assert_eq!(player.forget_at(), None);
        player.place(Some(streams.clone()), again + 2 * WITHOUT_STREAM);
        assert_eq!(player.seen, streams);
    }
}

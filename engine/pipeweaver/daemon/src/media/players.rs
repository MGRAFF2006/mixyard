//! The media players on the session bus (MPRIS).

use crate::media::Event;
use crate::media::decide::{Action, Playback, State};
use anyhow::{Context, Result};
use futures_lite::StreamExt;
use log::debug;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc::{self, Sender};
use zbus::fdo::DBusProxy;
use zbus::message::Type;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, MessageStream};

const PREFIX: &str = "org.mpris.MediaPlayer2";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// A player that hangs must not hold up the others.
const ANSWER: Duration = Duration::from_secs(2);

/// A player, as it was just read.
#[derive(Debug, Clone)]
pub struct Player {
    /// Its name on the bus.
    pub id: String,
    /// The connection that has the name: a request goes to this player or to none, and starts no
    /// program.
    pub owner: String,
    /// What it calls itself.
    pub name: String,
    pub process: Option<u32>,
    pub state: State,
}

/// Whether a bus name is a player's. playerctld repeats what others say, so a press would reach
/// them twice.
fn is_player(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|rest| rest != "playerctld")
}

/// Reports the players and what becomes of them, until the bus goes away.
pub async fn watch(events: Sender<Event>) {
    if let Err(e) = follow(&events).await {
        debug!("[Media] No players: {e:#}");
    }
    let _ = events.send(Event::Bus(None)).await;
}

async fn follow(events: &Sender<Event>) -> Result<()> {
    let connection = tokio::time::timeout(ANSWER, Connection::session());
    let connection = connection.await.context("the session bus hangs")??;
    let bus = DBusProxy::new(&connection).await?;
    let signal = || MatchRule::builder().msg_type(Type::Signal);
    let owners = signal()
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns(PREFIX)?
        .build();
    let mut owners = MessageStream::for_match_rule(owners, &connection, None).await?;
    let changes = signal()
        .interface(PROPERTIES)?
        .member("PropertiesChanged")?
        .path(PATH)?
        .arg(0, PLAYER)?
        .build();
    let mut changes = MessageStream::for_match_rule(changes, &connection, None).await?;
    let _ = events.send(Event::Bus(Some(connection.clone()))).await;

    // A player is read again whenever it says that something changed. Of several answers under way
    // only the last one asked for counts.
    let (answer, mut answers) = mpsc::channel::<(u64, String, Option<Player>)>(16);
    let mut asked = 0;
    let mut known: HashMap<String, (String, u64)> = HashMap::new();
    let mut read = |known: &mut HashMap<String, (String, u64)>, id: String, owner: String| {
        asked += 1;
        known.insert(id.clone(), (owner.clone(), asked));
        let (connection, answer, asked) = (connection.clone(), answer.clone(), asked);
        tokio::spawn(async move {
            let player = match tokio::time::timeout(ANSWER, look(&connection, &id, owner)).await {
                Ok(Ok(player)) => Some(player),
                Ok(Err(e)) => {
                    debug!("[Media] Cannot read {id}: {e}");
                    None
                }
                Err(_) => {
                    debug!("[Media] {id} does not answer");
                    None
                }
            };
            let _ = answer.send((asked, id, player)).await;
        });
    };
    let hangs = "the session bus hangs";
    let names = tokio::time::timeout(ANSWER, bus.list_names());
    for name in names.await.context(hangs)?? {
        if !is_player(&name) {
            continue;
        }
        let owner = tokio::time::timeout(ANSWER, bus.get_name_owner(name.inner().clone()));
        if let Ok(owner) = owner.await.context(hangs)? {
            read(&mut known, name.to_string(), owner.to_string());
        }
    }
    loop {
        tokio::select! {
            message = owners.next() => {
                let message = message.context("the session bus went away")??;
                let (id, _, owner): (String, String, String) = message.body().deserialize()?;
                if !is_player(&id) {
                    continue;
                }
                // Also when another program has the name now: that is another player.
                known.remove(&id);
                let _ = events.send(Event::PlayerGone(id.clone())).await;
                if !owner.is_empty() {
                    read(&mut known, id, owner);
                }
            }
            message = changes.next() => {
                let message = message.context("the session bus went away")??;
                let body = message.body();
                // Any program can send this; a wrong one is no reason to stop.
                let Ok((_, changed, invalid)) =
                    body.deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                let matters = |name: &String| name == "PlaybackStatus" || name.starts_with("Can");
                if !changed.keys().chain(&invalid).any(matters) {
                    continue;
                }
                let header = message.header();
                let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
                let its: Vec<_> = (known.iter())
                    .filter(|(_, (owner, _))| *owner == sender)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in its {
                    read(&mut known, id, sender.clone());
                }
            }
            Some((asked, id, player)) = answers.recv() => {
                if known.get(&id).is_some_and(|(_, last)| *last == asked) {
                    // What one that does not answer said before may be wrong by now.
                    let event = player.map_or(Event::PlayerGone(id), Event::Player);
                    let _ = events.send(event).await;
                }
            }
        }
    }
}

async fn look(connection: &Connection, id: &str, owner: String) -> Result<Player> {
    let get = async |interface: &str| -> Result<HashMap<String, OwnedValue>> {
        let reply = connection
            .call_method(
                Some(&*owner),
                PATH,
                Some(PROPERTIES),
                "GetAll",
                &(interface,),
            )
            .await?;
        Ok(reply.body().deserialize()?)
    };
    let player = get(PLAYER).await?;
    // Only for its name, and some have no more than the other interface.
    let about = get(PREFIX).await.unwrap_or_default();
    let bus = DBusProxy::new(connection).await?;
    let process = bus.get_connection_unix_process_id(owner.as_str().try_into()?);
    let process = process.await.ok();
    let name = about
        .get("Identity")
        .and_then(|name| name.downcast_ref().ok());
    let name = name.filter(|name: &String| !name.is_empty());
    let short = id.trim_start_matches(PREFIX).trim_start_matches('.');
    Ok(Player {
        name: name.unwrap_or_else(|| short.to_string()),
        process,
        state: state(&player),
        id: id.to_string(),
        owner,
    })
}

fn state(properties: &HashMap<String, OwnedValue>) -> State {
    let playback = properties.get("PlaybackStatus");
    let playback = playback.and_then(|value| value.downcast_ref::<String>().ok());
    let refuses = |property| {
        let value = properties.get(property);
        value.is_some_and(|value| matches!(value.downcast_ref(), Ok(false)))
    };
    let all = refuses("CanControl");
    State {
        playback: match playback.as_deref() {
            Some("Playing") => Playback::Playing,
            Some("Paused") => Playback::Paused,
            Some("Stopped") => Playback::Stopped,
            _ => Playback::Unknown,
        },
        refuses: [
            (Action::Play, "CanPlay"),
            (Action::Pause, "CanPause"),
            (Action::Next, "CanGoNext"),
            (Action::Previous, "CanGoPrevious"),
        ]
        .into_iter()
        .filter(|(_, property)| all || refuses(property))
        .map(|(action, _)| action)
        .collect(),
    }
}

/// Asks a player to do something.
pub async fn ask(connection: &Connection, owner: &str, action: Action) -> Result<()> {
    let method = action.method();
    let call = connection.call_method(Some(owner), PATH, Some(PLAYER), method, &());
    tokio::time::timeout(ANSWER, call)
        .await
        .context("it does not answer")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn a_player_that_repeats_the_others_is_none() {
        assert!(is_player("org.mpris.MediaPlayer2.firefox.instance_1_23"));
        assert!(!is_player("org.mpris.MediaPlayer2.playerctld"));
        assert!(!is_player("org.mpris.MediaPlayer2"));
        assert!(!is_player("org.mpris.MediaPlayer2x.y"));
    }

    #[test]
    fn what_a_player_does_not_mention_it_can_do() {
        let read = |properties: &[(&str, Value)]| {
            let owned =
                |(name, value): &(&str, Value)| (name.to_string(), value.try_to_owned().unwrap());
            state(&properties.iter().map(owned).collect())
        };
        assert_eq!(read(&[]), State::default());
        let paused = ("PlaybackStatus", Value::from("Paused"));
        let radio = read(&[
            paused,
            ("CanGoNext", false.into()),
            ("CanPlay", true.into()),
        ]);
        assert_eq!(radio.playback, Playback::Paused);
        assert_eq!(radio.refuses, [Action::Next]);
        assert_eq!(read(&[("CanControl", false.into())]).refuses.len(), 4);
    }
}

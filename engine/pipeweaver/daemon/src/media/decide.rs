//! What one press of a button does. Pure: the players heard on the output come in, what to ask of
//! which player goes out.

use std::collections::BTreeSet;

/// What a button asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// Play/pause, and also play: many headsets do not know whether something plays, and only
    /// ever send "play".
    Toggle,
    /// Pause and stop. It never starts anything: headsets send it when they are taken off.
    Pause,
    Next,
    Previous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Play,
    Pause,
    Next,
    Previous,
}

impl Action {
    /// The method of `org.mpris.MediaPlayer2.Player`.
    pub fn method(self) -> &'static str {
        match self {
            Action::Play => "Play",
            Action::Pause => "Pause",
            Action::Next => "Next",
            Action::Previous => "Previous",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Playback {
    Playing,
    Paused,
    Stopped,
    /// It did not say.
    #[default]
    Unknown,
}

/// What a player says of itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    pub playback: Playback,
    /// What it cannot do now.
    pub refuses: Vec<Action>,
}

/// A player heard on the output. Times are the service's count of what happened, not a clock.
#[derive(Debug, Clone)]
pub struct Heard<'a> {
    pub id: &'a str,
    pub state: &'a State,
    /// When it last began to play.
    pub started: u64,
    /// When it last began or ceased to play.
    pub played: u64,
}

/// The players a press on this output paused, and when.
#[derive(Debug, Clone, Default)]
pub struct Paused {
    players: BTreeSet<String>,
    at: u64,
}

/// What a press of `button` does with the players `heard` on the output. With `primary` they are
/// those of the one application chosen for it. `paused` is what presses on this output paused
/// before; it holds until one of the players heard here plays again.
pub fn decide(
    button: Button,
    heard: &[Heard],
    primary: bool,
    paused: &mut Paused,
    now: u64,
) -> Vec<(String, Action)> {
    let ask = |players: Vec<&Heard>, action: Action| {
        (players.into_iter())
            .filter(|player| !player.state.refuses.contains(&action))
            .map(|player| (player.id.to_string(), action))
            .collect::<Vec<_>>()
    };
    let is = |playback| move |player: &&Heard| player.state.playback == playback;
    let playing: Vec<_> = heard.iter().filter(is(Playback::Playing)).collect();
    if heard.iter().any(|player| player.started > paused.at) {
        *paused = Paused::default();
    }
    match button {
        Button::Next | Button::Previous => {
            let action = match button {
                Button::Next => Action::Next,
                _ => Action::Previous,
            };
            let from = if playing.is_empty() {
                heard.iter().collect()
            } else {
                playing
            };
            let one = from.into_iter().max_by_key(|player| player.played);
            ask(one.into_iter().collect(), action)
        }
        Button::Toggle | Button::Pause if !playing.is_empty() => {
            let asked = ask(playing, Action::Pause);
            // One that still plays from the last press does not make it forget the others.
            (paused.players).extend(asked.iter().map(|(id, _)| id.clone()));
            paused.at = now;
            asked
        }
        Button::Pause => vec![],
        Button::Toggle => {
            let resting: Vec<_> = heard.iter().filter(is(Playback::Paused)).collect();
            let again: Vec<_> = (resting.iter().copied())
                .filter(|player| paused.players.contains(player.id))
                .collect();
            if !again.is_empty() {
                return ask(again, Action::Play);
            }
            // The chosen application may also be started from a stop.
            let stopped = heard.iter().filter(is(Playback::Stopped));
            let last = (resting.into_iter())
                .max_by_key(|player| player.played)
                .or_else(|| (stopped.max_by_key(|player| player.played)).filter(|_| primary));
            ask(last.into_iter().collect(), Action::Play)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Playback::{Paused as Rests, Playing, Stopped, Unknown};

    /// Players on one output, as the service keeps them.
    #[derive(Default)]
    struct Output {
        players: Vec<(&'static str, State, u64, u64)>,
        paused: Paused,
        now: u64,
        primary: bool,
    }

    impl Output {
        fn set(&mut self, id: &'static str, playback: Playback) {
            self.now += 1;
            if !self.players.iter().any(|p| p.0 == id) {
                self.players.push((id, State::default(), 0, 0));
            }
            let player = self.players.iter_mut().find(|p| p.0 == id).unwrap();
            if playback == Playing {
                player.2 = self.now;
            }
            player.3 = self.now;
            player.1.playback = playback;
        }

        fn refuse(&mut self, id: &str, action: Action) {
            let player = self.players.iter_mut().find(|p| p.0 == id).unwrap();
            player.1.refuses.push(action);
        }

        /// A press whose requests no player follows.
        fn ignored(&mut self, button: Button) -> Vec<(String, Action)> {
            let heard: Vec<_> = (self.players.iter())
                .map(|(id, state, started, played)| Heard {
                    id,
                    state,
                    started: *started,
                    played: *played,
                })
                .collect();
            decide(button, &heard, self.primary, &mut self.paused, self.now)
        }

        /// A press, and the players do as they are asked.
        fn press(&mut self, button: Button) -> Vec<String> {
            let asked = self.ignored(button);
            let mut said = vec![];
            for (id, action) in asked {
                let id = self.players.iter().find(|p| p.0 == id).unwrap().0;
                match action {
                    Action::Play => self.set(id, Playing),
                    Action::Pause => self.set(id, Rests),
                    _ => {}
                }
                said.push(format!("{} {id}", action.method()));
            }
            said
        }
    }

    #[test]
    fn a_second_press_resumes_exactly_what_the_first_paused() {
        let mut output = Output::default();
        output.set("radio", Playing);
        output.set("radio", Rests);
        output.set("music", Playing);
        output.set("video", Playing);
        for _ in 0..2 {
            assert_eq!(output.press(Button::Toggle), ["Pause music", "Pause video"]);
            assert_eq!(output.press(Button::Toggle), ["Play music", "Play video"]);
        }
    }

    #[test]
    fn with_nothing_remembered_the_last_one_that_paused_plays() {
        let mut output = Output::default();
        assert!(output.press(Button::Toggle).is_empty());
        for id in ["music", "video"] {
            output.set(id, Playing);
        }
        output.set("music", Rests);
        output.set("video", Rests);
        output.set("silent", Unknown);
        output.set("ended", Stopped);
        assert_eq!(output.press(Button::Toggle), ["Play video"]);
    }

    #[test]
    fn what_was_paused_is_forgotten_once_something_plays_here_again() {
        let mut output = Output::default();
        output.set("music", Playing);
        output.press(Button::Toggle);
        // Started and paused in its own window.
        output.set("video", Playing);
        output.set("video", Rests);
        assert_eq!(output.press(Button::Toggle), ["Play video"]);
        // The next pause does not bring the music back either.
        assert_eq!(output.press(Button::Toggle), ["Pause video"]);
        assert_eq!(output.press(Button::Toggle), ["Play video"]);
    }

    #[test]
    fn a_player_that_does_not_pause_does_not_make_it_forget_the_others() {
        let mut output = Output::default();
        output.set("deaf", Playing);
        output.set("music", Playing);
        assert_eq!(output.ignored(Button::Toggle).len(), 2);
        output.set("music", Rests);
        assert_eq!(output.press(Button::Toggle), ["Pause deaf"]);
        assert_eq!(output.press(Button::Toggle), ["Play deaf", "Play music"]);
    }

    #[test]
    fn a_remembered_player_that_stopped_or_left_is_not_started() {
        let mut output = Output::default();
        output.set("music", Playing);
        output.set("video", Playing);
        output.press(Button::Toggle);
        output.set("music", Stopped);
        assert_eq!(output.press(Button::Toggle), ["Play video"]);
        output.press(Button::Toggle);
        output.players.retain(|p| p.0 != "video");
        assert!(output.press(Button::Toggle).is_empty());
    }

    #[test]
    fn pause_and_stop_never_start_anything() {
        let mut output = Output::default();
        output.set("music", Playing);
        assert_eq!(output.press(Button::Pause), ["Pause music"]);
        assert!(output.press(Button::Pause).is_empty());
        // As when a headset is taken off and put on again.
        assert_eq!(output.press(Button::Toggle), ["Play music"]);
    }

    #[test]
    fn next_goes_to_one_player_only() {
        let mut output = Output::default();
        output.set("music", Playing);
        output.set("video", Playing);
        assert_eq!(output.press(Button::Next), ["Next video"]);
        output.set("video", Rests);
        assert_eq!(output.press(Button::Previous), ["Previous music"]);
        output.set("music", Rests);
        assert_eq!(output.press(Button::Next), ["Next music"]);
        // Not another one instead.
        output.refuse("music", Action::Next);
        assert!(output.press(Button::Next).is_empty());
    }

    #[test]
    fn a_player_is_not_asked_for_what_it_cannot_do() {
        let mut output = Output::default();
        output.set("live", Playing);
        output.set("music", Playing);
        output.refuse("live", Action::Pause);
        assert_eq!(output.press(Button::Toggle), ["Pause music"]);
    }

    #[test]
    fn only_a_chosen_application_starts_from_a_stop() {
        let mut output = Output::default();
        output.set("music", Stopped);
        assert!(output.press(Button::Toggle).is_empty());
        output.primary = true;
        assert_eq!(output.press(Button::Toggle), ["Play music"]);
    }
}

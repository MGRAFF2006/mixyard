import assert from "node:assert/strict";
import {test} from "node:test";
import {choices, notes} from "../src/app/media_keys.js";

const audio = {
  applications: {Source: {zen: {Zen: []}, discord: {Chromium: []}, slack: {Chromium: []}}, Target: {obs: {OBS: []}}},
  profile: {application_routes: {Source: {spotify: {Spotify: "id"}}, Target: {}}},
};

test("the applications that play or have a channel can be chosen", () => {
  assert.deepEqual(choices(audio).map(choice => choice.label), [
    "What the desktop decides", "Everything heard here", "Only Chromium (discord)", "Only Chromium (slack)",
    "Only Spotify", "Only Zen",
  ]);
  assert.deepEqual(choices(audio).filter(choice => choice.selected).map(choice => choice.keys), ["Off"]);
});

test("a chosen application stays in the list while it does not run", () => {
  const keys = {Primary: {process: "mpv", name: "mpv"}};
  const chosen = choices(audio, keys).filter(choice => choice.selected);
  assert.deepEqual(chosen, [{keys, label: "Only mpv", selected: true}]);
});

test("the menu says what is missing, and only while Mixyard handles the buttons", () => {
  const device = {media_keys: "Heard", attached_devices: [{name: "bluez", description: "Headset"}]};
  const state = {buttons: ["NoAccess"], players: [], unplaced: [], no_session_bus: false};
  assert.deepEqual(notes({...device, media_keys: "Off"}, state), []);
  assert.deepEqual(notes(device, undefined), []);
  assert.deepEqual(notes(device, state).map(note => note.problem), [true, false]);
  const works = {...state, buttons: ["Active"], players: [{name: "Zen", playing: true}]};
  assert.deepEqual(notes(device, works), [{problem: false, text: "Now: Zen"}]);
  assert.match(notes({...device, attached_devices: []}, {...state, buttons: []})[0].text, /Choose a device/);
});

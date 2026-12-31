import assert from "node:assert/strict";
import {test} from "node:test";
import {
  atStart, byThemselvesText, key, notice, resume, resumeProblems, waitingText, withdraw,
} from "../src/app/known_devices.js";

const device = (name, state, more = {}) => ({
  direction: "Target", name, description: `The ${name}`, state, listing: `id-${name}`,
  at_start: true, unrecognisable: null, built_in: false, problem: null, by_itself: false, ...more,
});

test("one click takes the devices that wait, and never another one under their name", () => {
  const devices = [
    device("phones", "Waiting"), device("mic", "Unsure", {direction: "Source"}),
    device("fake", "Different"), device("gone", "Missing"), device("used", "InUse"),
  ];
  const {waiting, others} = notice(devices);
  assert.deepEqual(resume(waiting), {
    "ResumeDevices": [["Target", "phones", "id-phones"], ["Source", "mic", "id-mic"]],
  });
  assert.equal(waitingText(waiting[0]), "The phones (output)");
  assert.match(waitingText(waiting[1]), /cannot tell for certain/);
  assert.deepEqual(others.map(o => [o.known.name, o.usable]), [["fake", true], ["gone", false]]);
  assert.match(others[0].text, /not the output you allowed/);
});

test("a device that was put off is asked for again once it appears anew", () => {
  const phones = device("phones", "Waiting");
  const later = new Set([key(phones)]);
  assert.equal(notice([phones], later).waiting.length, 0);
  assert.equal(notice([{...phones, listing: "id-2"}], later).waiting.length, 1);
});

test("a missing device says whether it comes back by itself", () => {
  const text = at_start => notice([device("phones", "Missing", {at_start})]).others[0].text;
  assert.match(text(true), /as soon as it is\.$/);
  assert.match(text(false), /asks once it is\.$/);
});

test("devices used without asking are always named, also when put off", () => {
  const mic = device("mic", "InUse", {direction: "Source", by_itself: true});
  const {byThemselves} = notice([mic, device("phones", "InUse")], new Set([key(mic)]));
  assert.equal(byThemselvesText(byThemselves), "Listening without asking, as you chose: The mic.");
  assert.equal(byThemselvesText([]), "");
});

test("the menu offers the switch only for a device that is known and can be recognised", () => {
  const devices = [device("phones", "InUse"), device("mic", "InUse", {direction: "Source", at_start: false})];
  assert.deepEqual(atStart(devices, "Target", "phones").command, {"SetAllowedAtStart": ["Target", "phones", "id-phones", false]});
  const mic = atStart(devices, "Source", "mic");
  assert.deepEqual(mic.command, {"SetAllowedAtStart": ["Source", "mic", "id-mic", true]});
  assert.match(mic.text, /listens/);
  assert.equal(atStart(devices, "Target", "mic"), null);
  assert.equal(atStart([device("phones", "Waiting")], "Target", "phones"), null);
  const nameless = atStart([device("x", "InUse", {unrecognisable: "it has no serial number"})], "Target", "x");
  assert.equal(nameless.command, undefined);
  assert.match(nameless.text, /it has no serial number$/);
  // One that is not there can only be switched off.
  assert.equal(atStart([device("x", "Missing", {at_start: false})], "Target", "x"), null);
  assert.equal(atStart([device("x", "Missing")], "Target", "x").on, true);
  // The status of a daemon from before.
  assert.equal(atStart(undefined, "Target", "phones"), null);
  assert.deepEqual(notice(undefined), {waiting: [], others: [], byThemselves: []});
});

test("with built-in sound the menu says what else is allowed", () => {
  const note = direction =>
    atStart([device("card", "InUse", {direction, built_in: true})], direction, "card").note;
  assert.match(note("Source"), /plugged into the jack/);
  assert.match(note("Target"), /speakers/);
  assert.equal(atStart([device("phones", "InUse")], "Target", "phones").note, null);
});

test("each device that did not come back is named, and all that did are not", () => {
  const answer = {Pipewire: {Resumed: [
    {direction: "Target", name: "phones", used: true, problem: null},
    {direction: "Source", name: "mic", used: false, problem: "it has gone"},
    {direction: "Target", name: "gone", used: true, problem: "not attached to Two"},
  ]}};
  const lines = resumeProblems(answer, [device("mic", "Waiting", {direction: "Source"})]).split("\n");
  assert.deepEqual(lines, ["“The mic” is not used: it has gone", "“gone” is used again, but not attached to Two"]);
  assert.equal(resumeProblems({Pipewire: {Resumed: [answer.Pipewire.Resumed[0]]}}), null);
  assert.equal(resumeProblems({Pipewire: "Ok"}), null);
});

test("a device is taken back by its name, whatever node it is now", () => {
  assert.deepEqual(withdraw("Source", "mic"), {"WithdrawDevice": ["Source", "mic"]});
});

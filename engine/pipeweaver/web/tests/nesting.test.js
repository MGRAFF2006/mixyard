import assert from "node:assert/strict";
import {test} from "node:test";
import {contents, goesInto, reach, refusal, route, viaNote} from "../src/app/nesting.js";

const mix = name => ({id: name.toLowerCase(), name});
const profile = {
  mixes: ["Stream", "Headphones", "Music", "Other"].map(mix),
  sends: [
    {source: "spotify", mix: "music"}, {source: "vlc", mix: "music"},
    {source: "spotify", mix: "stream"}, {source: "game", mix: "headphones"},
  ],
  submix_sends: [{from: "music", into: "headphones"}, {from: "headphones", into: "stream"}],
};

test("a mix contains what the mixes in it contain, counted by the ways it gets there", () => {
  const found = contents(profile);
  assert.deepEqual([...found.get("headphones")].sort(), [["game", 1], ["spotify", 1], ["vlc", 1]]);
  assert.deepEqual([...found.get("stream")].sort(), [["game", 1], ["spotify", 2], ["vlc", 1]]);
  assert.equal(found.get("other").size, 0);
  assert.equal(goesInto(profile, "music"), "Headphones");
  assert.equal(goesInto(profile, "stream"), "");
  // The profile of a daemon that knows no mix sends, and the one before the first status.
  assert.equal(contents({...profile, submix_sends: undefined}).get("headphones").size, 1);
  assert.equal(contents({}).size, 0);
});

test("a muted way is named, and does not add up", () => {
  const muted = {...profile, submix_sends: [{...profile.submix_sends[0], muted: true}, profile.submix_sends[1]]};
  assert.equal(contents(muted).get("stream").get("spotify"), 2);
  assert.equal(contents(muted, true).get("stream").get("spotify"), 1);
  assert.equal(contents(muted, true).get("headphones").has("vlc"), false);
  // The lowest level is silence too.
  const lowest = {...profile, submix_sends: [{...profile.submix_sends[0], muted: false, gain_db: -90}, profile.submix_sends[1]]};
  assert.deepEqual(contents(lowest, true), contents(muted, true));
  assert.equal(contents(lowest).get("stream").get("spotify"), 2);
  const headphones = {name: "Headphones", audible: true};
  assert.equal(viaNote([], true, 1), "");
  assert.equal(viaNote([headphones], false, 1), "via Headphones");
  assert.equal(viaNote([headphones], true, 2), "also via Headphones: adds up");
  assert.equal(viaNote([{...headphones, audible: false}], true, 1), "also via Headphones (silent)");
  // Twice through the one mix that brings it.
  assert.equal(viaNote([headphones], false, 2), "via Headphones: adds up");
});

test("every mix a mix goes into is known, and a large grid is quick", () => {
  assert.deepEqual([...reach(profile).get("music")].sort(), ["headphones", "stream"]);
  assert.equal(reach(profile).get("stream").size, 0);
  const mixes = Array.from({length: 32}, (_, i) => ({id: i, name: `${i}`}));
  const full = {
    mixes,
    sends: Array.from({length: 64}, (_, source) => ({source, mix: 0, muted: false})),
    submix_sends: mixes.flatMap(a => mixes.filter(b => b.id > a.id)
      .map(b => ({from: a.id, into: b.id, muted: false}))),
  };
  const start = performance.now();
  assert.equal(contents(full, true).get(31).get(0), 2 ** 30);
  assert.equal(reach(full).get(0).size, 31);
  assert.ok(performance.now() - start < 500);
});

test("a connection that would close a loop is refused with the way it takes", () => {
  const [stream, headphones, music, other] = profile.mixes;
  assert.deepEqual(route(profile, "music", "stream"), ["music", "headphones", "stream"]);
  assert.equal(refusal(profile, stream, music).text, "gets Music");
  assert.match(refusal(profile, stream, music).reason, /Music → Headphones → Stream/);
  assert.match(refusal(profile, headphones, music).reason, /^Headphones cannot go into Music/);
  assert.match(refusal(profile, music, music).reason, /itself/);
  assert.equal(refusal(profile, music, stream), null, "a second way is no loop");
  assert.equal(refusal(profile, other, music), null);
});

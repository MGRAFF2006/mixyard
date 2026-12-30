import assert from "node:assert/strict";
import {test} from "node:test";
import {contents, goesInto, refusal, route} from "../src/app/nesting.js";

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

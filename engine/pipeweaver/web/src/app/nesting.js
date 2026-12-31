// Mixes that go into other mixes, as the profile has them. The daemon refuses loops, so there are
// none here.

import {MIN_SEND_DB} from "./fader_law.js";

// A function for the sends with this value of `key`, without a search for each.
function lookup(sends = [], key) {
  const by = new Map();
  for (const send of sends) {
    if (!by.has(send[key])) by.set(send[key], []);
    by.get(send[key]).push(send);
  }
  return value => by.get(value) || [];
}

// The engine plays nothing of a send at the lowest level either.
export const isSilent = send => send.muted || send.gain_db <= MIN_SEND_DB;

// For each mix (by id) the sources in it, each with the number of ways it gets there: its own
// send and those of the mixes it is in. More than one adds up. With `audible` only the ways without
// a silent send.
export function contents(profile, audible = false) {
  const counts = send => !audible || !isSilent(send);
  const sendsInto = lookup(profile.sends, "mix");
  const mixesInto = lookup(profile.submix_sends, "into");
  const known = new Map();
  const of = (mix) => {
    if (known.has(mix)) return known.get(mix);
    const sources = new Map();
    known.set(mix, sources);
    const add = (source, ways) => sources.set(source, (sources.get(source) || 0) + ways);
    for (const send of sendsInto(mix).filter(counts)) add(send.source, 1);
    for (const send of mixesInto(mix).filter(counts)) {
      of(send.from).forEach((ways, source) => add(source, ways));
    }
    return sources;
  };
  (profile.mixes || []).forEach(mix => of(mix.id));
  return known;
}

// How a source gets into a mix besides its own send, in a few words: `through` are the mixes that
// bring it, `ways` the number of all its audible ways there.
export function viaNote(through, own, ways) {
  if (!through.length) return "";
  const names = through.map(({name, audible}) => audible ? name : `${name} (silent)`).join(", ");
  return `${own ? "also " : ""}via ${names}${ways > 1 ? ": adds up" : ""}`;
}

// For each mix (by id) the mixes it goes into, directly or through others.
export function reach(profile) {
  const next = lookup(profile.submix_sends, "from");
  const known = new Map();
  const of = mix => {
    if (!known.has(mix)) {
      const found = new Set();
      known.set(mix, found);
      for (const {into} of next(mix)) {
        found.add(into);
        of(into).forEach(further => found.add(further));
      }
    }
    return known.get(mix);
  };
  (profile.mixes || []).forEach(mix => of(mix.id));
  return known;
}

// The names of the mixes that a mix (by id) goes into itself.
export function goesInto({mixes = [], submix_sends = []}, from) {
  return mixes.filter(mix => submix_sends.some(send => send.from === from && send.into === mix.id))
    .map(mix => mix.name).join(", ");
}

// The shortest way from one mix into another, both included, or null.
export function route(profile, from, to) {
  const lines = [[from]];
  const seen = new Set([from]);
  for (const line of lines) {
    const end = line[line.length - 1];
    if (end === to) return line;
    for (const send of profile.submix_sends || []) {
      if (send.from === end && !seen.has(send.into)) {
        seen.add(send.into);
        lines.push([...line, send.into]);
      }
    }
  }
  return null;
}

// Why one mix cannot go into another: a few words for the cell and a sentence, or null.
export function refusal(profile, from, into) {
  if (from.id === into.id) {
    return {text: "–", reason: "A mix cannot go into itself"};
  }
  const way = route(profile, into.id, from.id);
  if (!way) return null;
  const name = id => profile.mixes.find(mix => mix.id === id)?.name;
  return {
    text: `gets ${into.name}`,
    reason: `${from.name} cannot go into ${into.name}, which already goes into it `
      + `(${way.map(name).join(" → ")}): a mix cannot feed itself`,
  };
}

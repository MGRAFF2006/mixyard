// Mixyard: the real devices the user allowed before, for the notice at the top of the page and the
// channel menu. The daemon decides what each is now (`known_devices` in its status).

export const label = known => known.description ?? known.name;

const kind = known => known.direction === "Source" ? "microphone" : "output";

// What the notice says. `later` holds the keys of the devices the user does not want now.
export function notice(devices = [], later = new Set()) {
  const of = (...states) => devices.filter(d => states.includes(d.state) && !later.has(key(d)));
  return {
    // Those one click brings back.
    waiting: of("Waiting", "Unsure"),
    // Each needs a look: a text, and whether the user can take it as it is.
    others: of("Different", "Ambiguous", "Unusable", "Missing").map(known => ({
      known,
      text: TEXTS[known.state](known),
      usable: known.state === "Different",
    })),
    // Always shown: nobody was asked about these since the start.
    byThemselves: devices.filter(d => d.by_itself),
  };
}

// Another appearance of the device is another question.
export const key = known => `${known.direction} ${known.name} ${known.listing}`;

const TEXTS = {
  Different: known => `“${label(known)}” is not the ${kind(known)} you allowed: another device has its name now.`,
  Ambiguous: known => `Several devices are named “${label(known)}”. Mixyard uses none of them: disconnect the others.`,
  Unusable: known => `“${label(known)}” cannot be used at the moment.`,
  Missing: known => `“${label(known)}” is not connected. `
    + (known.at_start ? "Mixyard uses it again as soon as it is." : "Mixyard asks once it is."),
};

export function waitingText(known) {
  let text = `${label(known)} (${kind(known)})`;
  if (known.state === "Unsure") text += ", if it is the same one: Mixyard cannot tell for certain";
  if (known.problem) text += `. It did not come back by itself: ${known.problem}`;
  return text;
}

export function resume(devices) {
  return {"ResumeDevices": devices.map(known => [known.direction, known.name, known.listing])};
}

// What the daemon could not do of it, from its answer; null if all is back.
export function resumeProblems(answer, devices = []) {
  const problems = (answer?.Pipewire?.Resumed ?? []).filter(device => device.problem);
  if (!problems.length) return null;
  return problems.map(({direction, name, used, problem}) => {
    const known = devices.find(d => d.direction === direction && d.name === name);
    return `“${known ? label(known) : name}” ${used ? "is used again, but" : "is not used:"} ${problem}`;
  }).join("\n");
}

// Takes a microphone's consent or an output's arming back, and forgets the device. By its name: it can
// have gone, or come back, since the page showed it.
export function withdraw(direction, name) {
  return {"WithdrawDevice": [direction, name]};
}

export function byThemselvesText(devices) {
  const names = direction => devices.filter(d => d.direction === direction).map(label).join(", ");
  const [microphones, outputs] = [names("Source"), names("Target")];
  return [
    microphones && `Listening without asking, as you chose: ${microphones}.`,
    outputs && `Playing without asking: ${outputs}.`,
  ].filter(Boolean).join(" ");
}

// The channel menu's entry for an attached device: a switch, or a sentence where there is none.
export function atStart(devices = [], direction, name) {
  const known = devices.find(d => d.direction === direction && d.name === name);
  if (!known || !["InUse", "Missing"].includes(known.state)) return null;
  if (known.unrecognisable) return {text: `Mixyard asks at every start: ${known.unrecognisable}`};
  // It is switched on only for the device that is there.
  if (known.state === "Missing" && !known.at_start) return null;
  return {
    on: known.at_start,
    text: direction === "Source"
      ? "Allow at every start: it listens from then on, without asking"
      : "Allow at every start",
    note: known.built_in ? BUILT_IN[direction] : null,
    command: {"SetAllowedAtStart": [direction, name, known.listing, !known.at_start]},
  };
}

// The desktop switches between them, and to Mixyard they are one device.
const BUILT_IN = {
  Source: "Built-in sound: it listens to whichever is in use, the built-in microphone or one plugged into the jack.",
  Target: "Built-in sound: without headphones in the jack it plays through the speakers.",
};

// Mixyard: what the play and skip buttons of an output's devices act on, for the channel menu.

const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/** The settings to choose from: off, everything heard there, or one of the applications that play. */
export function choices(audio, current = "Off") {
  const found = new Map();
  const add = (process, name) => found.set(`${process}/${name}`, {process, name});
  for (const list of [audio.applications.Source, audio.profile.application_routes.Source]) {
    for (const [process, names] of Object.entries(list ?? {})) {
      for (const name of Object.keys(names)) add(process, name);
    }
  }
  if (current.Primary) add(current.Primary.process, current.Primary.name);
  const applications = [...found.values()].sort((a, b) => a.name.localeCompare(b.name));
  const shared = (name) => applications.filter(app => app.name === name).length > 1;
  const chosen = ({process, name}) =>
    current.Primary?.process === process && current.Primary?.name === name;
  return [
    {keys: "Off", label: "What the desktop decides", selected: current === "Off"},
    {keys: "Heard", label: "Everything heard here", selected: current === "Heard"},
    ...applications.map(({process, name}) => ({
      keys: {Primary: {process, name}},
      label: `Only ${name}${shared(name) ? ` (${process})` : ""}`,
      selected: chosen({process, name}),
    })),
  ];
}

const REASONS = {
  NotConnected: "not connected",
  NotFound: "no buttons found",
  Ambiguous: "not clear which buttons are its own",
  OtherKeys: "its buttons come with volume or other keys, which would stop working",
  NoAccess: "you may not read its buttons (group “input”)",
  Busy: "another program has its buttons",
  Shared: "another output with this device has its buttons",
};

/** One line for each thing worth knowing while Mixyard handles the buttons. */
export function notes(device, state) {
  if (!state || same(device.media_keys ?? "Off", "Off")) return [];
  const lines = [];
  if (device.attached_devices.length === 0) lines.push({problem: true, text: "Choose a device first"});
  device.attached_devices.forEach((attached, index) => {
    const reason = REASONS[state.buttons[index]];
    if (reason) lines.push({problem: true, text: `${attached.description ?? attached.name}: ${reason}`});
  });
  if (state.no_session_bus) {
    lines.push({problem: true, text: "Players cannot be reached (no session bus)"});
    return lines;
  }
  const players = state.players.map(player => player.name).join(", ");
  lines.push({problem: false, text: players ? `Now: ${players}` : "Now: no player is heard here"});
  if (state.unplaced.length > 0) {
    lines.push({problem: true, text: `Not clear where it plays: ${state.unplaced.join(", ")}`});
  }
  return lines;
}

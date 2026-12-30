// What the effects panel knows about the engine's rack (src/dsp/rack.rs) beyond the ranges the
// daemon reports: units, how its sliders feel, and the curve its equalizer has.

/** Parameters whose steps the ear hears as ratios. */
const LOGARITHMIC = /_(freq|attack|release|time|q)$|_ratio$/;

export function unitOf(symbol) {
  if (/_freq$/.test(symbol)) return 'Hz';
  if (/_(attack|hold|release|time)$/.test(symbol)) return 'ms';
  if (/^delay_(mix|feedback)$/.test(symbol)) return '%';
  if (/_ratio$/.test(symbol)) return ': 1';
  if (/_q$/.test(symbol)) return '';
  return 'dB';
}

export function isLogarithmic(symbol) {
  return LOGARITHMIC.test(symbol);
}

/** Slider position 0..1 of a value, and back. */
export function toPosition(value, {min, max, logarithmic}) {
  if (logarithmic) return Math.log(value / min) / Math.log(max / min);
  return (value - min) / (max - min);
}

export function fromPosition(position, {min, max, logarithmic}) {
  if (logarithmic) return min * (max / min) ** position;
  return min + (max - min) * position;
}

/** As many digits as are worth reading. */
export function rounded(value) {
  if (Math.abs(value) >= 100) return Math.round(value);
  return Math.round(value * 10) / 10;
}

export function roundedFor(symbol, value) {
  return /_q$/.test(symbol) ? Math.round(value * 100) / 100 : rounded(value);
}

/** The number someone typed: "2,5k", "1.500 Hz", "−5 dB", "1 s", "4:1"; undefined if it is none. */
export function parseValue(typed, unit) {
  const text = typed.trim().toLowerCase().replace("−", "-");
  const match = /^([+-]?\d+(?:[.,]\d+)?)\s*(k|khz|hz|ms|s|db|%|:\s*1)?$/.exec(text);
  if (!match) return undefined;
  const [, number, suffix] = match;
  // "1.500" is fifteen hundred where that can be meant.
  if (/^\d{1,3}[.,]\d{3}$/.test(number) && !suffix?.startsWith("k") && suffix !== "s"
    && (unit === "Hz" || unit === "ms")) {
    return Number(number.replace(/[.,]/, ""));
  }
  const value = Number(number.replace(",", "."));
  const thousands = (unit === "Hz" && suffix?.startsWith("k")) || (unit === "ms" && suffix === "s");
  return thousands ? value * 1000 : value;
}

export const BANDS = [
  {label: 'Low', shape: 'low', freq: 'eq_low_freq', gain: 'eq_low_gain'},
  {label: '1', shape: 'bell', freq: 'eq_1_freq', gain: 'eq_1_gain', q: 'eq_1_q'},
  {label: '2', shape: 'bell', freq: 'eq_2_freq', gain: 'eq_2_gain', q: 'eq_2_q'},
  {label: '3', shape: 'bell', freq: 'eq_3_freq', gain: 'eq_3_gain', q: 'eq_3_q'},
  {label: 'High', shape: 'high', freq: 'eq_high_freq', gain: 'eq_high_gain'},
];

// The RBJ cookbook filters, which the rack's filters equal. The rate moves the curve only near
// the top end.
const RATE = 48000;

function coefficients(shape, frequency, gain, q) {
  const a = 10 ** (gain / 40);
  const w = 2 * Math.PI * Math.min(frequency / RATE, 0.49);
  const c = Math.cos(w);
  const alpha = Math.sin(w) / (2 * q);
  const s = 2 * Math.sqrt(a) * alpha;
  switch (shape) {
    case 'bell':
      return [[1 + alpha * a, -2 * c, 1 - alpha * a], [1 + alpha / a, -2 * c, 1 - alpha / a]];
    case 'low':
      return [
        [a * (a + 1 - (a - 1) * c + s), 2 * a * (a - 1 - (a + 1) * c), a * (a + 1 - (a - 1) * c - s)],
        [a + 1 + (a - 1) * c + s, -2 * (a - 1 + (a + 1) * c), a + 1 + (a - 1) * c - s],
      ];
    case 'high':
      return [
        [a * (a + 1 + (a - 1) * c + s), -2 * a * (a - 1 + (a + 1) * c), a * (a + 1 + (a - 1) * c - s)],
        [a + 1 - (a - 1) * c + s, 2 * (a - 1 - (a + 1) * c), a + 1 - (a - 1) * c - s],
      ];
    default: // low cut
      return [[(1 + c) / 2, -(1 + c), (1 + c) / 2], [1 + alpha, -2 * c, 1 - alpha]];
  }
}

function magnitude(p, w) {
  return Math.hypot(
    p[0] + p[1] * Math.cos(w) + p[2] * Math.cos(2 * w),
    p[1] * Math.sin(w) + p[2] * Math.sin(2 * w),
  );
}

/** The gain in dB of the equalizer and low cut that are on, at each frequency. */
export function response(value, frequencies) {
  const filters = [];
  if (value('eq_on')) {
    for (const band of BANDS) {
      filters.push(coefficients(band.shape, value(band.freq), value(band.gain),
        band.q ? value(band.q) : Math.SQRT1_2));
    }
  }
  if (value('lowcut_on')) {
    filters.push(coefficients('cut', value('lowcut_freq'), 0, 0.541196));
    filters.push(coefficients('cut', value('lowcut_freq'), 0, 1.306563));
  }
  return frequencies.map((frequency) => {
    const w = (2 * Math.PI * frequency) / RATE;
    return filters.reduce(
      (sum, [b, a]) => sum + 20 * Math.log10(Math.max(magnitude(b, w) / magnitude(a, w), 1e-6)), 0);
  });
}

/** Noise stays within this range; what swings more was a voice or a bang. */
const STEADY_DB = 10;
/** How far above the room's noise the gate opens. */
const ABOVE_NOISE = 6;
/** Where a voice should peak. */
export const VOICE_PEAK = -10;

/** The highest of the readings, and the level of the pauses between: all but the lowest few. */
function heardRange(heard) {
  const sorted = [...heard].sort((a, b) => a - b);
  return {highest: sorted.at(-1) ?? -120, quiet: sorted[Math.floor(sorted.length / 20)] ?? -120};
}

/** What readings of a silent moment (dBFS) mean for the gate: {threshold, noise} or {problem}. */
export function measureRoom(heard, {min, max}) {
  const {highest, quiet} = heardRange(heard);
  if (highest <= -100) return {problem: "No sound arrived, so there was nothing to measure."};
  if (highest > -25 || highest - quiet > STEADY_DB) {
    return {problem: "That was not a quiet moment: a voice or another sound came through. Try again and stay silent until it is done."};
  }
  return {noise: highest, threshold: Math.min(max, Math.max(min, Math.ceil(highest) + ABOVE_NOISE))};
}

/** What readings of a voice behind a gain (dB) mean for that gain: {gain, peak} or {problem}. */
export function measureVoice(heard, gain, {min, max}) {
  const {highest, quiet} = heardRange(heard);
  if (highest < -90 || highest - gain < -70) {
    return {problem: "Mixyard heard no voice. Is the right microphone allowed in this channel's menu?"};
  }
  if (highest - quiet < STEADY_DB) {
    return {problem: "Mixyard heard only a steady sound. Speak a few sentences until it is done."};
  }
  const next = Math.round(Math.min(max, Math.max(min, gain + VOICE_PEAK - highest)));
  return {gain: next, peak: Math.round(highest + next - gain)};
}

const STAGES =  ["lowcut_on", "gate_on", "eq_on", "comp_on", "delay_on", "limiter_on"];
/** They fit the room and the microphone, not the sound. */
const OF_THE_ROOM = ["enabled", "gate_threshold", "gate_own"];

/**
 * The preset these values are, or the one they came from (`changed`) while most values are still
 * its own. Nobody hears the values of a stage that is off.
 */
export function matchPreset(presets, value) {
  if (!STAGES.some((stage) => value(stage))) return undefined;
  const stage = (symbol) => symbol.split('_')[0];
  let best;
  for (const preset of presets) {
    // Another set of stages is another sound, but for one switched by hand.
    const switched = STAGES.filter((stage) => value(stage) !== Object.values(preset.values[stage])[0]);
    if (switched.length > 1) continue;
    let differs = 0;
    for (const [symbol, typed] of Object.entries(preset.values)) {
      if (OF_THE_ROOM.includes(symbol)) continue;
      const wanted = Object.values(typed)[0];
      const own = value(symbol);
      if (typeof wanted === 'boolean') {
        if (wanted !== own) differs += 1;
      } else if ((value(`${stage(symbol)}_on`) || Object.values(preset.values[`${stage(symbol)}_on`])[0])
        && Math.abs(own - wanted) > 1e-3 * Math.max(1, Math.abs(wanted))) {
        differs += 1;
      }
    }
    if (best === undefined || differs < best.differs) best = {preset, differs};
  }
  return best && best.differs <= 6 ? {preset: best.preset, changed: best.differs > 0} : undefined;
}

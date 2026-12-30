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

/**
 * The preset these values are, or the one they came from (`changed`) while most values are still
 * its own. A preset does not set the input gain, and nobody hears the values of a stage that is off.
 */
export function matchPreset(presets, value) {
  const stage = (symbol) => symbol.split('_')[0];
  let best;
  for (const preset of presets) {
    let differs = 0;
    for (const [symbol, typed] of Object.entries(preset.values)) {
      if (symbol === 'enabled') continue;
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

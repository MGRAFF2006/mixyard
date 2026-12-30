import assert from "node:assert/strict";
import {test} from "node:test";
import {
  fromPosition, matchPreset, measureRoom, measureVoice, parseValue, response, toPosition,
} from "../src/views/desktop/filters/filter/effects/rack.js";

test("a typed number means what it says", () => {
  const cases = [
    ["1k", "Hz", 1000], ["2,5k", "Hz", 2500], ["1.500", "Hz", 1500], ["440", "Hz", 440],
    ["1s", "ms", 1000], ["1,000", "ms", 1000], ["−5", "dB", -5], ["3,5", "dB", 3.5], ["6 dB", "dB", 6],
    ["4:1", ": 1", 4], ["loud", "dB", undefined], ["", "dB", undefined], ["12abc", "dB", undefined],
  ];
  for (const [typed, unit, value] of cases) assert.equal(parseValue(typed, unit), value, typed);
});

test("slider positions come back as the same value", () => {
  for (const range of [{min: 20, max: 20000, logarithmic: true}, {min: -80, max: 0, logarithmic: false}]) {
    for (const value of [range.min, (range.min + range.max) / 2, range.max]) {
      assert.ok(Math.abs(fromPosition(toPosition(value, range), range) - value) < 1e-6 * Math.abs(value || 1));
    }
  }
});

const GATE = {min: -80, max: 0};
const GAIN = {min: -24, max: 36};
/** Four seconds of readings: words 25 dB over the noise between them. */
const voice = (peak) => Array.from({length: 80}, (_, i) => (i % 4 === 0 ? peak - 35 : peak - (i % 7)));

test("a silent room sets the gate above its noise", () => {
  const noise = Array.from({length: 80}, (_, i) => -57.4 + (i % 3));
  assert.deepEqual(measureRoom(noise, GATE), {noise: -55.4, threshold: -49});
});

test("a voice, however quiet, is not taken for the room", () => {
  assert.ok(measureRoom(voice(-35), GATE).problem);
  assert.ok(measureRoom([], GATE).problem);
});

test("a voice sets the gain it needs on top of the one it had", () => {
  assert.deepEqual(measureVoice(voice(-22), 0, GAIN), {gain: 12, peak: -10});
  assert.deepEqual(measureVoice(voice(-4), 12, GAIN), {gain: 6, peak: -10});
  // Where the gain ends, the note says where the voice really is.
  assert.deepEqual(measureVoice(voice(-60), 0, GAIN), {gain: 36, peak: -24});
});

test("silence and steady noise are no voice", () => {
  assert.ok(measureVoice(Array(80).fill(-120), 0, GAIN).problem);
  assert.ok(measureVoice(Array.from({length: 80}, (_, i) => -55 + (i % 3)), 0, GAIN).problem);
});

const stages = (on) => Object.fromEntries(
  ["lowcut", "gate", "eq", "comp", "delay", "limiter"].map((s) => [`${s}_on`, {Bool: on.includes(s)}]));
const PRESETS = [
  {id: "voice", values: {...stages(["gate", "comp"]), comp_ratio: {Float32: 3}, gate_threshold: {Float32: -48}, delay_time: {Float32: 100}}},
  {id: "guard", values: {...stages(["limiter"]), comp_ratio: {Float32: 3}, gate_threshold: {Float32: -50}, delay_time: {Float32: 100}}},
];
const reader = (preset, changes = {}) => {
  const all = {...Object.fromEntries(Object.entries(preset.values).map(([k, v]) => [k, Object.values(v)[0]])), ...changes};
  return (symbol) => all[symbol];
};

test("a preset is recognised, also after small changes, and nothing is none", () => {
  assert.deepEqual(matchPreset(PRESETS, reader(PRESETS[0])), {preset: PRESETS[0], changed: false});
  assert.equal(matchPreset(PRESETS, reader(PRESETS[0], {comp_ratio: 5})).changed, true);
  // The gate's threshold is the room's, and a stage that is off is not heard.
  assert.equal(matchPreset(PRESETS, reader(PRESETS[0], {gate_threshold: -30, delay_time: 7})).changed, false);
  assert.equal(matchPreset(PRESETS, reader(PRESETS[1], {limiter_on: false})), undefined);
});

test("the drawn curve is the filter's", () => {
  const values = {eq_on: true, lowcut_on: false, eq_low_freq: 120, eq_low_gain: 0, eq_1_freq: 300, eq_1_gain: 0, eq_1_q: 1,
    eq_2_freq: 1000, eq_2_gain: 12, eq_2_q: 0.7, eq_3_freq: 3500, eq_3_gain: 0, eq_3_q: 1, eq_high_freq: 8000, eq_high_gain: -6};
  const [centre, shelf] = response((symbol) => values[symbol], [1000, 8000]);
  assert.ok(Math.abs(centre - 12) < 0.1, `${centre}`);
  assert.ok(shelf < -1 && shelf > -3.5, `${shelf}`);
});

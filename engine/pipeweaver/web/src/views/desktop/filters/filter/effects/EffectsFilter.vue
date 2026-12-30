<script>
import {getFilterConfig, setFilterValues} from "@/app/filters.js";
import {websocket, websocket_meter} from "@/app/sockets.js";
import {store} from "@/app/store.js";
import {DeviceType, get_device_type} from "@/app/util.js";
import Toggle from "@/views/desktop/filters/layout/inputs/Toggle.vue";
import EffectSlider from "./EffectSlider.vue";
import EqualizerCurve from "./EqualizerCurve.vue";
import LevelMeter from "./LevelMeter.vue";
import {BANDS, matchPreset, measureRoom, measureVoice} from "./rack.js";

const SILENT = -120;
const NOTHING = {
  input: SILENT, gate: SILENT, compressor: SILENT, output: SILENT,
  gate_reduction: 0, compressor_reduction: 0, limiter_reduction: 0,
};
/** How far a level falls between two readings (every 50 ms), so that a peak can be read. */
const FALL_DB = 1.5;
/** Where speech should peak. */
const VOICE = [-18, -6];
/** The engine's state follows its answer to a change within this time. */
const STATE_FOLLOWS_MS = 300;
const LISTEN_MS = {room: 4000, voice: 6000};

export default {
  name: "EffectsFilter",
  components: {Toggle, EffectSlider, EqualizerCurve, LevelMeter},
  props: {
    filterId: {type: String, required: true},
    deviceId: {type: String, required: true},
  },

  data() {
    return {
      levels: NOTHING,
      band: 1,
      /** Values on their way to the engine: shown until its state has them. */
      sent: {},
      queued: {},
      nextPreset: undefined,
      /** Which change each of them came with. */
      sentAt: {},
      changes: 0,
      busy: false,
      error: undefined,
      /** What is being measured: {what, ends, highest}. */
      listening: undefined,
      note: undefined,
      lastSound: Date.now(),
      now: Date.now(),
    };
  },

  computed: {
    params() {
      const parameters = getFilterConfig(this.filterId)?.parameters ?? [];
      return Object.fromEntries(parameters.map((p) => [p.symbol, p]));
    },
    isMicrophone() {
      return get_device_type(this.deviceId) === DeviceType.PhysicalSource;
    },
    presets() {
      // Those for this kind of channel, and one of the others only if it is in use.
      return this.allPresets.filter(
        (preset) => preset.microphone === this.isMicrophone || preset.id === this.current?.preset.id);
    },
    allPresets() {
      return store.effectPresets;
    },
    current() {
      // One made for the other kind of channel only if it is exactly that one.
      const other = matchPreset(this.allPresets, this.value);
      if (other && !other.changed) return other;
      return matchPreset(this.allPresets.filter((p) => p.microphone === this.isMicrophone), this.value);
    },
    activeBand() {
      return BANDS[this.band];
    },
    enabled() {
      return this.value("enabled");
    },
    noSound() {
      return this.now - this.lastSound > 4000;
    },
    voiceZone() {
      return this.isMicrophone ? VOICE : undefined;
    },
  },

  watch: {
    filterId() {
      this.stopMeter();
      this.startMeter();
    },
  },

  mounted() {
    this.startMeter();
  },
  beforeUnmount() {
    this.stopMeter();
  },

  methods: {
    stored(symbol) {
      return Object.values(this.params[symbol].value)[0];
    },
    value(symbol) {
      return this.sent[symbol] ?? this.stored(symbol);
    },
    param(symbol) {
      return this.params[symbol];
    },

    /**
     * Sends the newest values, one request at a time: a fast hand must not build up a queue. A
     * preset goes before values set after it, and instead of those set before it.
     */
    async set(values) {
      this.error = undefined;
      Object.assign(this.sent, values);
      this.changes += 1;
      for (const symbol of Object.keys(values)) this.sentAt[symbol] = this.changes;
      Object.assign(this.queued, values);
      await this.send();
    },
    async send() {
      if (this.busy) return;
      this.busy = true;
      try {
        while (this.nextPreset !== undefined || Object.keys(this.queued).length > 0) {
          if (this.nextPreset !== undefined) {
            const preset = this.nextPreset;
            this.nextPreset = undefined;
            await websocket.send_command({SetEffectPreset: [this.deviceId, preset]});
            continue;
          }
          const next = Object.entries(this.queued).map(([symbol, value]) => ({symbol, value}));
          this.queued = {};
          await setFilterValues(this.filterId, next);
          // From here on the engine's state counts: it may be changed elsewhere, too. A value that
          // was moved on meanwhile stays.
          const mine = Object.fromEntries(next.map(({symbol}) => [symbol, this.sentAt[symbol]]));
          setTimeout(() => {
            for (const [symbol, at] of Object.entries(mine)) {
              if (this.sentAt[symbol] === at) delete this.sent[symbol];
            }
          }, STATE_FOLLOWS_MS);
        }
      } catch (error) {
        this.error = `${error}`;
        this.queued = {};
        this.sent = {};
        this.nextPreset = undefined;
      }
      this.busy = false;
    },
    setOne(symbol, value) {
      if (symbol === "gate_threshold") this.gateFits = undefined;
      this.set({[symbol]: value});
    },
    /** The room gets louder with the gain, so the gate's threshold goes along. */
    setGain(gain) {
      if (!this.value("gate_on")) {
        this.set({input_gain: gain});
        return;
      }
      this.gateFits ??= {gain: this.value("input_gain"), threshold: this.value("gate_threshold")};
      const {min, max} = this.param("gate_threshold");
      const threshold = this.gateFits.threshold + gain - this.gateFits.gain;
      this.set({
        input_gain: gain,
        gate_threshold: Math.round(Math.min(max, Math.max(min, threshold)) * 10) / 10,
      });
      if (this.note?.what === "room") this.note = undefined;
    },

    async choose(preset) {
      this.error = undefined;
      this.note = undefined;
      this.gateFits = undefined;
      this.sent = {};
      this.queued = {};
      this.nextPreset = preset.id;
      await this.send();
    },

    startMeter() {
      this.levels = NOTHING;
      this.lastSound = Date.now();
      this.meter = websocket_meter.register_callback(this.filterId, this.measured);
      // Without a running audio graph there are no readings to tell that nothing comes in.
      this.clock = setInterval(() => {
        this.now = Date.now();
        if (this.listening && this.now > this.listening.ends) this.heard();
      }, 250);
    },
    stopMeter() {
      websocket_meter.unregister_callback(this.meter);
      clearInterval(this.clock);
      this.listening = undefined;
    },
    measured(levels) {
      const falling = (next, last) => Math.max(next, last - FALL_DB);
      this.levels = Object.fromEntries(
        Object.keys(NOTHING).map((key) => [key, falling(levels[key], this.levels[key])]));
      if (levels.input > -100) this.lastSound = Date.now();
      if (this.listening && Date.now() > this.listening.from) {
        const level = this.listening.what === "room" ? levels.gate : levels.input;
        this.listening.heard.push(level);
      }
    },

    async listen(what) {
      this.note = undefined;
      if (this.listening) {
        this.listening = undefined;
        return;
      }
      const session = this.meter;
      // The gain counts only while the effects are on. The gate measures after the low cut, and
      // only while it is on.
      await this.set(what === "room" ? {gate_on: true, enabled: true} : {enabled: true});
      if (this.meter !== session) return; // closed meanwhile
      const from = Date.now() + 500;
      this.listening = {what, from, ends: from + LISTEN_MS[what], heard: []};
    },
    heard() {
      const {what, heard} = this.listening;
      this.listening = undefined;
      if (what === "room") {
        const {problem, noise, threshold} = measureRoom(heard, this.param("gate_threshold"));
        if (problem === undefined) this.setOne("gate_threshold", threshold);
        this.note = {what, text: problem
          ?? `Your room peaks at ${Math.round(noise)} dB. The gate now opens at ${threshold} dB.`};
        return;
      }
      const {problem, gain, peak} = measureVoice(heard, this.value("input_gain"), this.param("input_gain"));
      if (problem === undefined) this.setGain(gain);
      this.note = {what, text: problem
        ?? `Input gain set to ${gain > 0 ? "+" : ""}${gain} dB. Your voice now peaks near ${peak} dB.`};
    },
    secondsLeft() {
      return Math.max(1, Math.ceil((this.listening.ends - this.now) / 1000));
    },
    noteFor(what) {
      return this.note?.what === what ? this.note.text : undefined;
    },
  },
};
</script>

<template>
  <div class="rack">
    <section class="presets" aria-label="Presets">
      <button v-for="preset of presets" :key="preset.id" class="preset" :title="preset.description"
              :class="{chosen: current?.preset.id === preset.id}"
              :aria-pressed="current?.preset.id === preset.id && !current.changed"
              @click="choose(preset)">
        <span class="name">{{ preset.name }}
          <small v-if="current?.preset.id === preset.id && current.changed">changed, click to reset</small>
        </span>
        <span class="description">{{ preset.description }}</span>
      </button>
    </section>

    <div class="listen">
      <Toggle :value="enabled" aria-label="Effects on" @input="setOne('enabled', $event)"/>
      <span v-if="enabled">Effects are on. Switch them off to compare.</span>
      <span v-else class="warn">Effects are off: this channel sounds as it comes in.</span>
      <span v-if="error" class="warn" role="alert">{{ error }}</span>
      <span v-else-if="noSound" class="warn">No sound reaches this channel right now.</span>
    </div>

    <div class="stages" :class="{bypassed: !enabled}">
      <section class="stage">
        <header><h4>Input</h4></header>
        <LevelMeter label="Level" :level="levels.input" :zone="voiceZone"/>
        <EffectSlider label="Gain" :param="param('input_gain')" :value="value('input_gain')"
                      @change="setGain($event)"/>
        <template v-if="isMicrophone">
          <button class="action" :disabled="listening?.what === 'room'" @click="listen('voice')">
            {{ listening?.what === "voice" ? `Speak normally… ${secondsLeft()} (stop)` : "1. Set gain from my voice" }}
          </button>
          <p class="note" aria-live="polite">
            {{ noteFor("voice") ?? "Speech should peak inside the marked zone." }}</p>
        </template>
        <div class="switch-row">
          <Toggle :value="value('lowcut_on')" aria-label="Low cut"
                  @input="setOne('lowcut_on', $event)"/>
          <EffectSlider class="grow" label="Low cut below" :param="param('lowcut_freq')"
                        :value="value('lowcut_freq')" :disabled="!value('lowcut_on')"
                        @change="setOne('lowcut_freq', $event)"/>
        </div>
      </section>

      <section class="stage" :class="{off: !value('gate_on')}">
        <header>
          <h4>Gate</h4>
          <Toggle :value="value('gate_on')" aria-label="Gate" @input="setOne('gate_on', $event)"/>
        </header>
        <LevelMeter label="Level, opens at the line" :level="levels.gate" :active="value('gate_on')"
                    :threshold="value('gate_threshold')" threshold-label="Gate threshold"
                    @threshold="setOne('gate_threshold', $event)"/>
        <LevelMeter label="Turned down by" reduction :level="levels.gate_reduction"
                    :active="value('gate_on')"/>
        <template v-if="isMicrophone">
          <button class="action" :disabled="listening?.what === 'voice'" @click="listen('room')">
            {{ listening?.what === "room" ? `Stay silent… ${secondsLeft()} (stop)` : "2. Measure my room" }}
          </button>
          <p class="note" aria-live="polite">
            {{ noteFor("room") ?? "Turns the channel down while nobody speaks. Set the gain first, then measure." }}</p>
        </template>
        <p v-else class="note">Turns the channel down while it is quiet.</p>
        <EffectSlider label="Opens at" :param="param('gate_threshold')" :value="value('gate_threshold')"
                      @change="setOne('gate_threshold', $event)"/>
        <EffectSlider label="Turns down by at most" :param="param('gate_range')" :value="value('gate_range')"
                      @change="setOne('gate_range', $event)"/>
        <details>
          <summary>Timing and ratio</summary>
          <EffectSlider label="Ratio (high is a gate, low an expander)" :param="param('gate_ratio')"
                        :value="value('gate_ratio')" @change="setOne('gate_ratio', $event)"/>
          <EffectSlider label="Opens in" :param="param('gate_attack')" :value="value('gate_attack')"
                        @change="setOne('gate_attack', $event)"/>
          <EffectSlider label="Stays open for" :param="param('gate_hold')" :value="value('gate_hold')"
                        @change="setOne('gate_hold', $event)"/>
          <EffectSlider label="Closes in" :param="param('gate_release')" :value="value('gate_release')"
                        @change="setOne('gate_release', $event)"/>
        </details>
      </section>

      <section class="stage wide" :class="{off: !value('eq_on')}">
        <header>
          <h4>Equalizer</h4>
          <Toggle :value="value('eq_on')" aria-label="Equalizer" @input="setOne('eq_on', $event)"/>
        </header>
        <EqualizerCurve :value="value" :param="param" :selected="band" @select="band = $event"
                        :active="value('eq_on') || value('lowcut_on')" @change="set"/>
        <p class="note">Drag a point. The wheel on a point makes it wider or narrower.</p>
        <div class="band">
          <EffectSlider :label="`Band ${activeBand.label} gain`" :param="param(activeBand.gain)"
                        :value="value(activeBand.gain)" @change="setOne(activeBand.gain, $event)"/>
          <EffectSlider label="Frequency" :param="param(activeBand.freq)" :value="value(activeBand.freq)"
                        @change="setOne(activeBand.freq, $event)"/>
          <EffectSlider v-if="activeBand.q" label="Narrow (Q)" :param="param(activeBand.q)"
                        :value="value(activeBand.q)" @change="setOne(activeBand.q, $event)"/>
        </div>
      </section>

      <section class="stage" :class="{off: !value('comp_on')}">
        <header>
          <h4>Compressor</h4>
          <Toggle :value="value('comp_on')" aria-label="Compressor" @input="setOne('comp_on', $event)"/>
        </header>
        <LevelMeter label="Level, works above the line" :level="levels.compressor" :active="value('comp_on')"
                    :threshold="value('comp_threshold')" threshold-label="Compressor threshold"
                    @threshold="setOne('comp_threshold', Math.max(-60, $event))"/>
        <LevelMeter label="Turned down by" reduction :level="levels.compressor_reduction"
                    :active="value('comp_on')"/>
        <p class="note">Evens out quiet and loud.
          {{ isMicrophone ? "3 to 8 dB on loud words sounds natural." : "The more it turns down, the closer they get." }}</p>
        <EffectSlider label="Works above" :param="param('comp_threshold')" :value="value('comp_threshold')"
                      @change="setOne('comp_threshold', $event)"/>
        <EffectSlider label="Ratio" :param="param('comp_ratio')" :value="value('comp_ratio')"
                      @change="setOne('comp_ratio', $event)"/>
        <EffectSlider label="Then louder by" :param="param('comp_makeup')"
                      :value="value('comp_makeup')" @change="setOne('comp_makeup', $event)"/>
        <details>
          <summary>Timing and knee</summary>
          <EffectSlider label="Attack" :param="param('comp_attack')" :value="value('comp_attack')"
                        @change="setOne('comp_attack', $event)"/>
          <EffectSlider label="Release" :param="param('comp_release')" :value="value('comp_release')"
                        @change="setOne('comp_release', $event)"/>
          <EffectSlider label="Soft knee" :param="param('comp_knee')" :value="value('comp_knee')"
                        @change="setOne('comp_knee', $event)"/>
        </details>
      </section>

      <section class="stage" :class="{off: !value('delay_on')}">
        <header>
          <h4>Delay</h4>
          <Toggle :value="value('delay_on')" aria-label="Delay" @input="setOne('delay_on', $event)"/>
        </header>
        <p class="note">Holds the sound back, to match a camera, or adds an echo.</p>
        <EffectSlider label="Time" :param="param('delay_time')" :value="value('delay_time')"
                      @change="setOne('delay_time', $event)"/>
        <EffectSlider label="Delayed share" hint="0: only the original, 50: both, 100: only the delayed sound" :param="param('delay_mix')"
                      :value="value('delay_mix')" @change="setOne('delay_mix', $event)"/>
        <EffectSlider label="Repeats" :param="param('delay_feedback')" :value="value('delay_feedback')"
                      @change="setOne('delay_feedback', $event)"/>
      </section>

      <section class="stage" :class="{off: !value('limiter_on')}">
        <header>
          <h4>Limiter</h4>
          <Toggle :value="value('limiter_on')" aria-label="Limiter" @input="setOne('limiter_on', $event)"/>
        </header>
        <LevelMeter label="Output level" :level="levels.output"/>
        <LevelMeter label="Turned down by" reduction :level="levels.limiter_reduction"
                    :active="value('limiter_on')"/>
        <p class="note">Nothing leaves this channel louder than the ceiling. Adds 1.5 ms.</p>
        <EffectSlider label="Ceiling" :param="param('limiter_ceiling')" :value="value('limiter_ceiling')"
                      @change="setOne('limiter_ceiling', $event)"/>
        <details>
          <summary>Timing</summary>
          <EffectSlider label="Release" :param="param('limiter_release')" :value="value('limiter_release')"
                        @change="setOne('limiter_release', $event)"/>
        </details>
      </section>
    </div>
  </div>
</template>

<style scoped>
.rack {
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

button {
  font: inherit;
  color: var(--text);
}

button:focus-visible, summary:focus-visible {
  outline: 2px solid var(--cyan);
  outline-offset: 2px;
}

.presets {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
  gap: 8px;
}

.preset {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 10px 12px;
  text-align: left;
  background: var(--mix-button-background);
  border: var(--border-subtle);
  border-radius: 4px;
  cursor: pointer;
}

.preset:hover {
  border-color: #5f84b3;
}

.preset.chosen {
  border-color: var(--cyan);
  background: #17303c;
}

.preset .name {
  font-weight: bold;
}

.preset small {
  font-weight: normal;
  color: var(--orange);
}

.preset .description, .note {
  color: #97a3b1;
  line-height: 1.35;
}

.listen {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 12px;
  min-height: 24px;
}

.warn {
  color: var(--orange);
}

.stages {
  max-width: 1380px;
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(270px, 100%), 1fr));
  gap: 12px;
  align-items: start;
}

.stage {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 12px;
  background: var(--mix-background);
  border: var(--border-subtle);
  border-radius: 4px;
}

@media (min-width: 900px) {
  .stage.wide {
    grid-column: span 2;
  }
}

.stage header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  min-height: 22px;
}

.stage h4 {
  margin: 0;
  font-size: 1.1em;
}

.stage.off > :not(header), .bypassed .stage > :not(header) {
  opacity: 0.55;
}

.note {
  margin: 0;
}

.switch-row {
  display: flex;
  gap: 12px;
  align-items: flex-start;
}

.grow {
  flex: 1;
}

.action {
  padding: 7px 10px;
  background: #1f3a4a;
  border: 1px solid #3f7f9c;
  border-radius: 4px;
  cursor: pointer;
}

.action:disabled {
  opacity: 0.4;
  cursor: default;
}

.action:hover:enabled {
  background: #285064;
}

.band {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: 12px;
}

details {
  border-top: var(--border-subtle);
  padding-top: 8px;
}

details[open] summary {
  margin-bottom: 10px;
}

details .effect-slider + .effect-slider {
  margin-top: 10px;
}

summary {
  cursor: pointer;
  color: #97a3b1;
}
</style>

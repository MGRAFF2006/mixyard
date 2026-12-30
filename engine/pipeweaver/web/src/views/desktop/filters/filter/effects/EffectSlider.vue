<script>
import {fromPosition, isLogarithmic, parseValue, roundedFor, toPosition, unitOf} from "./rack.js";

const STEPS = 1000;

export default {
  name: "EffectSlider",
  emits: ["change"],
  props: {
    param: {type: Object, required: true},
    value: {type: Number, required: true},
    label: {type: String, required: true},
    hint: {type: String, default: undefined},
    disabled: {type: Boolean, default: false},
    /** For a parameter the rack does not know: its unit, on a linear scale. */
    unitText: {type: String, default: undefined},
  },

  computed: {
    range() {
      return {
        min: this.param.min,
        max: this.param.max,
        logarithmic: this.unitText === undefined && isLogarithmic(this.param.symbol),
      };
    },
    unit() {
      return this.unitText ?? unitOf(this.param.symbol);
    },
    shown() {
      return this.round(this.value);
    },
    position() {
      return Math.round(toPosition(this.value, this.range) * STEPS);
    },
    steps() {
      return STEPS;
    },
  },

  methods: {
    round(value) {
      // A range of one, such as a share, needs two digits.
      if (this.param.max <= 1) return Math.round(value * 100) / 100;
      return roundedFor(this.param.symbol, value);
    },
    slide(event) {
      const value = fromPosition(event.target.value / STEPS, this.range);
      this.$emit("change", this.round(value));
    },
    type(event) {
      const value = parseValue(event.target.value, this.unit);
      if (value !== undefined) {
        this.$emit("change", Math.min(this.param.max, Math.max(this.param.min, value)));
      }
      this.$nextTick(() => {
        event.target.value = this.shown;
      });
    },
    /** The first Escape takes back what was typed; the next one is the window's. */
    cancel(event) {
      this.cancelled = event.target.value !== `${this.shown}`;
      if (!this.cancelled) return;
      event.target.value = this.shown;
      event.target.select();
    },
    cancelledKey(event) {
      if (this.cancelled) event.stopPropagation();
      this.cancelled = false;
    },
  },
};
</script>

<template>
  <div class="effect-slider" :class="{disabled}" :title="hint">
    <label>{{ label }}</label>
    <span class="entry">
      <input class="number" type="text" inputmode="decimal" :value="shown" :disabled="disabled"
             :aria-label="`${label}, ${unit}`" @change="type" @keyup.enter="$event.target.blur()"
             @focus="$event.target.select()"
             @keydown.esc="cancel" @keyup.esc="cancelledKey"/>
      <span class="unit">{{ unit }}</span>
    </span>
    <input class="slide" type="range" min="0" :max="steps" :value="position" :disabled="disabled"
           :aria-label="label" :aria-valuetext="`${shown} ${unit}`" @input="slide"/>
  </div>
</template>

<style scoped>
.effect-slider {
  display: grid;
  grid-template-columns: 1fr auto;
  align-items: center;
  gap: 2px 8px;
}

.effect-slider.disabled {
  opacity: 0.45;
}

.entry {
  display: flex;
  align-items: baseline;
  gap: 4px;
}

.number {
  width: 5ch;
  padding: 2px 4px;
  text-align: right;
  font: inherit;
  font-variant-numeric: tabular-nums;
  color: var(--text);
  background: transparent;
  border: 1px solid transparent;
  border-radius: 3px;
}

.number:hover:enabled, .number:focus {
  border-color: var(--border-colour);
}

.unit {
  width: 2.2em;
  color: #8b97a5;
}

.slide {
  grid-column: 1 / -1;
  width: 100%;
  margin: 0;
  height: 20px;
  accent-color: var(--cyan);
}
</style>

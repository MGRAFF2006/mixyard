<script>
import {fromPosition, isLogarithmic, roundedFor, toPosition, unitOf} from "./rack.js";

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
  },

  computed: {
    range() {
      return {
        min: this.param.min,
        max: this.param.max,
        logarithmic: isLogarithmic(this.param.symbol),
      };
    },
    unit() {
      return unitOf(this.param.symbol);
    },
    shown() {
      return roundedFor(this.param.symbol, this.value);
    },
    position() {
      return Math.round(toPosition(this.value, this.range) * STEPS);
    },
    steps() {
      return STEPS;
    },
  },

  methods: {
    slide(event) {
      const value = fromPosition(event.target.value / STEPS, this.range);
      this.$emit("change", roundedFor(this.param.symbol, value));
    },
    type(event) {
      const value = Number.parseFloat(event.target.value.replace(",", "."));
      if (Number.isFinite(value)) {
        this.$emit("change", Math.min(this.param.max, Math.max(this.param.min, value)));
      }
      event.target.value = this.shown;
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
             @focus="$event.target.select()"/>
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

<script>
// A horizontal level in dBFS, or with `reduction` how much an effect turns down. A threshold on it
// can be dragged where the level shows it belongs.
const FLOOR = -72;

export default {
  name: "LevelMeter",
  emits: ["threshold"],
  props: {
    label: {type: String, required: true},
    level: {type: Number, required: true},
    reduction: {type: Boolean, default: false},
    threshold: {type: Number, default: undefined},
    thresholdLabel: {type: String, default: "Threshold"},
    /** From and to in dB: where the level should peak. */
    zone: {type: Array, default: undefined},
    active: {type: Boolean, default: true},
  },

  computed: {
    floor() {
      return this.reduction ? -24 : FLOOR;
    },
    fill() {
      if (!this.active) return 0;
      const db = this.reduction ? this.level : this.level - this.floor;
      return Math.min(1, Math.max(0, db / -this.floor));
    },
    text() {
      if (!this.active) return "off";
      if (this.reduction) return this.level < 0.05 ? "0 dB" : `−${this.level.toFixed(1)} dB`;
      return this.level <= this.floor ? "silent" : `${this.level.toFixed(0).replace("-", "−")} dB`;
    },
    over() {
      return !this.reduction && this.active && this.level > -0.1;
    },
  },

  methods: {
    percent(db) {
      return `${Math.min(100, Math.max(0, (1 - db / this.floor) * 100))}%`;
    },
  },
};
</script>

<template>
  <div class="meter">
    <div class="head">
      <span>{{ label }}</span>
      <span class="value" :class="{over}">{{ over ? "too loud" : text }}</span>
    </div>
    <div class="track" :class="{reduction}">
      <div v-if="zone" class="zone"
           :style="{left: percent(zone[0]), right: `calc(100% - ${percent(zone[1])})`}"/>
      <div class="fill" :class="{over}" :style="{transform: `scaleX(${fill})`}"/>
      <template v-if="threshold !== undefined">
        <div class="mark" :style="{left: percent(threshold)}"/>
        <input type="range" :min="floor" max="0" step="1" :value="threshold"
               :aria-label="thresholdLabel" :aria-valuetext="`${threshold} dB`"
               @input="$emit('threshold', Number($event.target.value))"/>
      </template>
    </div>
  </div>
</template>

<style scoped>
.head {
  display: flex;
  justify-content: space-between;
  margin-bottom: 4px;
}

.value {
  color: #8b97a5;
  font-variant-numeric: tabular-nums;
}

.value.over {
  color: var(--orange);
}

.track {
  position: relative;
  height: 12px;
  border-radius: 3px;
  background: #0b1017;
}

.zone {
  position: absolute;
  inset: 0;
  background: rgba(79, 215, 255, 0.16);
  border: 1px solid rgba(79, 215, 255, 0.5);
  border-width: 0 1px;
}

.fill {
  position: absolute;
  inset: 3px 0;
  border-radius: 2px;
  background: var(--cyan);
  transform-origin: left;
  transition: transform 60ms linear;
}

.reduction .fill {
  background: var(--orange);
  transform-origin: right;
}

.fill.over {
  background: var(--orange);
}

.mark {
  position: absolute;
  top: -5px;
  bottom: -5px;
  width: 3px;
  margin-left: -1.5px;
  border-radius: 2px;
  background: #fff;
}

/* The whole meter takes the drag; the mark shows where it is. */
.track input {
  position: absolute;
  inset: -8px 0;
  width: 100%;
  margin: 0;
  opacity: 0;
  cursor: ew-resize;
}

.track:has(input:focus-visible) {
  outline: 2px solid var(--cyan);
  outline-offset: 6px;
}
</style>

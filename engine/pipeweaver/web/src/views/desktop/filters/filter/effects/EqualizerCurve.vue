<script>
import {BANDS, response} from "./rack.js";

const WIDTH = 640;
const HEIGHT = 220;
const LOW = 20;
const HIGH = 20000;
const RANGE = 20;
const STEPS = 160;

export default {
  name: "EqualizerCurve",
  emits: ["change", "select"],
  props: {
    /** symbol => current value */
    value: {type: Function, required: true},
    param: {type: Function, required: true},
    selected: {type: Number, required: true},
    active: {type: Boolean, required: true},
  },

  data() {
    return {dragging: undefined};
  },

  computed: {
    BANDS: () => BANDS,
    size: () => ({width: WIDTH, height: HEIGHT}),
    grid() {
      return {
        frequencies: [50, 100, 200, 500, 1000, 2000, 5000, 10000]
          .map((f) => ({x: this.x(f), text: f >= 1000 ? `${f / 1000}k` : f})),
        gains: [-12, 0, 12].map((db) => ({y: this.y(db), text: db > 0 ? `+${db}` : `${db}`.replace("-", "−")})),
      };
    },
    curve() {
      const frequencies = Array.from({length: STEPS + 1}, (_, i) => LOW * (HIGH / LOW) ** (i / STEPS));
      const points = response(this.value, frequencies)
        .map((db, i) => `${((i / STEPS) * WIDTH).toFixed(1)},${this.y(db).toFixed(1)}`);
      return {
        line: `M${points.join("L")}`,
        area: `M0,${this.y(0)}L${points.join("L")}L${WIDTH},${this.y(0)}Z`,
      };
    },
    handles() {
      return BANDS.map((band, index) => ({
        index,
        label: band.label,
        x: this.x(this.value(band.freq)),
        y: this.y(this.value(band.gain)),
      }));
    },
  },

  methods: {
    x(frequency) {
      return (Math.log(frequency / LOW) / Math.log(HIGH / LOW)) * WIDTH;
    },
    y(db) {
      return HEIGHT / 2 - (Math.max(-RANGE - 2, Math.min(RANGE + 2, db)) / RANGE) * (HEIGHT / 2);
    },
    clamp(symbol, value) {
      const {min, max} = this.param(symbol);
      return Math.min(max, Math.max(min, value));
    },
    move(index, frequency, gain) {
      const band = BANDS[index];
      this.$emit("change", {
        [band.freq]: Math.round(this.clamp(band.freq, frequency)),
        [band.gain]: Math.round(this.clamp(band.gain, gain) * 10) / 10,
      });
    },
    grab(event, index) {
      this.dragging = index;
      const band = BANDS[index];
      this.before = {[band.freq]: this.value(band.freq), [band.gain]: this.value(band.gain)};
      event.currentTarget.focus();
      this.$emit("select", index);
      this.$refs.plot.setPointerCapture(event.pointerId);
    },
    drag(event) {
      if (this.dragging === undefined) return;
      const box = this.$refs.plot.getBoundingClientRect();
      const across = (event.clientX - box.left) / box.width;
      const down = (event.clientY - box.top) / box.height;
      this.move(this.dragging, LOW * (HIGH / LOW) ** across, (0.5 - down) * 2 * RANGE);
    },
    key(event, index) {
      const band = BANDS[index];
      if (event.key === "Escape" && this.dragging !== undefined) {
        // Takes the drag back; the window stays.
        this.dragging = undefined;
        this.escaped = true;
        this.$emit("change", this.before);
        return;
      }
      if (event.key === "PageUp" || event.key === "PageDown") {
        event.preventDefault();
        this.widen(index, event.key === "PageDown" ? 1 : -1);
        return;
      }
      if (event.key === "Home") {
        event.preventDefault();
        this.$emit("change", {[band.gain]: 0});
        return;
      }
      const [across, up] = {
        ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, 1], ArrowDown: [0, -1],
      }[event.key] ?? [];
      if (across === undefined) return;
      event.preventDefault();
      this.move(index, this.value(band.freq) * 2 ** (across / 12), this.value(band.gain) + up * 0.5);
    },
    dropped(event) {
      if (this.escaped) event.stopPropagation();
      this.escaped = false;
    },
    widen(index, direction) {
      this.$emit("select", index);
      const {q} = BANDS[index];
      if (!q) return;
      const next = this.value(q) * (direction > 0 ? 1.1 : 1 / 1.1);
      this.$emit("change", {[q]: Math.round(this.clamp(q, next) * 100) / 100});
    },
    describe(handle) {
      const band = BANDS[handle.index];
      return `Band ${band.label}: ${this.value(band.gain)} dB at ${Math.round(this.value(band.freq))} Hz. Arrow keys move it, Page Up and Page Down change its width, Home sets 0 dB.`;
    },
  },
};
</script>

<template>
  <svg ref="plot" class="plot" :class="{inactive: !active}" :viewBox="`0 0 ${size.width} ${size.height}`"
       role="group" aria-label="Equalizer curve" @pointermove="drag" @pointerup="dragging = undefined"
       @pointercancel="dragging = undefined">
    <g class="grid">
      <template v-for="line of grid.frequencies" :key="line.text">
        <line :x1="line.x" :x2="line.x" y1="0" :y2="size.height"/>
        <text :x="line.x + 4" :y="size.height - 6">{{ line.text }}</text>
      </template>
      <template v-for="line of grid.gains" :key="line.text">
        <line x1="0" :x2="size.width" :y1="line.y" :y2="line.y" :class="{zero: line.text === '0'}"/>
        <text x="4" :y="line.y - 4">{{ line.text }}</text>
      </template>
    </g>
    <path class="area" :d="curve.area"/>
    <path class="line" :d="curve.line"/>
    <g v-for="handle of handles" :key="handle.index" class="handle" tabindex="0" role="button"
       :class="{selected: handle.index === selected}" :aria-label="describe(handle)"
       :transform="`translate(${handle.x},${handle.y})`" @pointerdown.prevent="grab($event, handle.index)"
       @focus="$emit('select', handle.index)" @keydown="key($event, handle.index)"
       @keyup.esc="dropped" @wheel.prevent="widen(handle.index, $event.deltaY)">
      <circle class="reach" r="20"/>
      <circle class="dot" r="11"/>
      <text dy="4">{{ handle.label[0] }}</text>
    </g>
  </svg>
</template>

<style scoped>
.plot {
  display: block;
  width: 100%;
  border-radius: 4px;
  background: #0b1017;
  touch-action: none;
}

.grid line {
  stroke: #1d2733;
}

.grid line.zero {
  stroke: #3a4a5d;
}

.grid text {
  fill: #728092;
  font-size: 11px;
}

.area {
  fill: rgba(79, 215, 255, 0.14);
}

.line {
  fill: none;
  stroke: var(--cyan);
  stroke-width: 2.5;
}

.inactive .line {
  stroke: #56616e;
}

.inactive .area {
  fill: none;
}

.handle {
  cursor: grab;
  outline: none;
}

.reach {
  fill: transparent;
}

.dot {
  fill: #16202b;
  stroke: #8fa3b8;
  stroke-width: 1.5;
}

.handle text {
  fill: var(--text);
  font-size: 11px;
  text-anchor: middle;
  pointer-events: none;
}

.selected .dot {
  fill: var(--cyan);
  stroke: var(--cyan);
}

.selected text {
  fill: #071018;
  font-weight: bold;
}

.handle:focus-visible .dot {
  stroke: #fff;
  stroke-width: 3;
}
</style>

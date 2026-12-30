<script>
import {getFilterConfig, setFilterValue} from "@/app/filters.js";
import EffectSlider from "@/views/desktop/filters/filter/effects/EffectSlider.vue";

/** What a person decides, and what is for fine tuning. */
const MAIN = [
  {symbol: "max_attenuation", label: "Take noise down by at most", unit: "dB"},
  {symbol: "vad_threshold", label: "How sure it must be that you speak", unit: "",
    hint: "Higher silences more that is not a voice, and may cut off quiet words. 0.7 fits most voices."},
];
const FINE = [
  {symbol: "gate_range", label: "Without a voice, turn everything down by", unit: "dB"},
  {symbol: "vad_grace_period", label: "Stay open after a word for", unit: "ms"},
  {symbol: "retroactive_vad_grace_period", label: "Open before a word by", unit: "ms",
    hint: "Keeps the first sound of a word. Delays the channel by the same time."},
  {symbol: "gate_attack", label: "Open in", unit: "ms"},
  {symbol: "gate_release", label: "Close in", unit: "ms"},
  {symbol: "mix", label: "Share of the cleaned sound (0 to 1)", unit: ""},
  {symbol: "side_reduction", label: "Take down what differs between left and right (0 to 1)", unit: ""},
];

export default {
  name: "NoiseReductionFilter",
  components: {EffectSlider},
  props: {
    filterId: {type: String, required: true},
    filterType: {type: String, required: true}
  },

  computed: {
    main: () => MAIN,
    fine: () => FINE,
  },

  methods: {
    getParam(symbol) {
      return getFilterConfig(this.filterId).parameters.find(p => p.symbol === symbol);
    },
    value(symbol) {
      return this.getParam(symbol).value.Float32;
    },
    set(symbol, value) {
      setFilterValue(this.filterId, symbol, value);
    },
  }
}
</script>

<template>
  <div class="noise">
    <p>Takes keyboard, fans and street noise out of a voice. Use it on a microphone or a call, not on
      music. It works best at the top of the list, before Effects.</p>
    <EffectSlider v-for="item of main" :key="item.symbol" :label="item.label" :param="getParam(item.symbol)"
                  :unit-text="item.unit" :hint="item.hint" :value="value(item.symbol)"
                  @change="set(item.symbol, $event)"/>
    <details>
      <summary>Fine tuning</summary>
      <EffectSlider v-for="item of fine" :key="item.symbol" :label="item.label" :param="getParam(item.symbol)"
                    :unit-text="item.unit" :hint="item.hint" :value="value(item.symbol)"
                    @change="set(item.symbol, $event)"/>
    </details>
  </div>
</template>

<style scoped>
.noise {
  max-width: 460px;
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

p {
  margin: 0;
  color: #97a3b1;
  line-height: 1.4;
}

details .effect-slider {
  margin-top: 14px;
}

summary {
  cursor: pointer;
  color: #97a3b1;
}
</style>

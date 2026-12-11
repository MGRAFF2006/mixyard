<script>
import {websocket_meter} from "@/app/sockets.js";

// Peak meter for one mix. The daemon reports percent on the node meter curve; above
// 100 the mix peaks over full scale. There is no limiter, so this is a warning only.
const OVER_HOLD_MS = 2000;

export default {
  name: "MixMeter",

  props: {
    mix_id: {type: String, required: true},
  },

  data() {
    return {
      percent: 0,
      overUntil: 0,
      now: 0,
      callback: null,
    }
  },

  computed: {
    over() {
      return this.overUntil > this.now;
    },
    width() {
      return `${Math.min(100, this.percent)}%`;
    }
  },

  mounted() {
    this.callback = websocket_meter.register_callback(this.mix_id, (percent) => {
      this.percent = percent;
      this.now = Date.now();
      if (percent > 100) {
        this.overUntil = this.now + OVER_HOLD_MS;
      }
    });
  },

  beforeUnmount() {
    if (this.callback !== null) {
      websocket_meter.unregister_callback(this.callback);
    }
  }
}
</script>

<template>
  <div class="meter-row">
    <div class="meter" role="meter" aria-label="Mix level" aria-valuemin="0" aria-valuemax="100"
         :aria-valuenow="Math.min(100, percent)">
      <div :style="{width}" class="fill"/>
    </div>
    <span v-if="over" class="over" role="status">Over 0 dBFS</span>
  </div>
</template>

<style scoped>
.meter-row {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 4px;
}

.meter {
  flex: 1;
  height: 6px;
  min-width: 60px;
  background: #3b413f;
  border-radius: 3px;
  overflow: hidden;
}

.fill {
  height: 100%;
  background: #02E9FC;
}

.over {
  color: #ff5c5c;
  font-size: 11px;
  font-weight: bold;
  white-space: nowrap;
}
</style>

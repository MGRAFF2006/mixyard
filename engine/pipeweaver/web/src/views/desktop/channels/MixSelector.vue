<script>
import {get_device_by_id} from "@/app/util.js";
import {store} from "@/app/store.js";
import {websocket} from "@/app/sockets.js";

// Chooses which mix a target plays.
export default {
  name: "MixSelector",

  props: {
    target_id: {type: String, required: true},
  },

  data() {
    return {error: null};
  },

  methods: {
    getMixes() {
      return store.getProfile().mixes || [];
    },

    getCurrentMix() {
      return get_device_by_id(this.target_id).mix;
    },

    changed(e) {
      const select = e.target;
      this.error = null;
      // SetTargetMix(Ulid, Ulid)
      websocket.send_command({"SetTargetMix": [this.target_id, select.value]}).catch(err => {
        // The daemon kept the previous mix: show that one again, and why.
        select.value = this.getCurrentMix();
        this.error = `Could not switch the mix: ${err}`;
      });
    }
  }
}
</script>

<template>
  <div class="mix-selector">
    <label :for="`${target_id}_mix`" class="visually-hidden">Mix</label>
    <select :id="`${target_id}_mix`" :value="getCurrentMix()" title="The mix this target plays"
            @change="changed">
      <option v-for="mix of getMixes()" :key="mix.id" :value="mix.id">{{ mix.name }}</option>
    </select>
    <div v-if="error" class="mix-error" role="alert">{{ error }}</div>
  </div>
</template>

<style scoped>
.mix-selector {
  border-top: var(--border);
  border-bottom: var(--border);
  background-color: rgba(60, 60, 60, 1);
}

select {
  width: 100%;
  padding: 6px 4px;
  color: #fff;
  font-weight: bold;
  background: transparent;
  border: none;
  text-align: center;
}

.mix-error {
  padding: 4px;
  color: #ff9b9b;
  font-size: 0.8em;
  text-align: center;
}

select option {
  background-color: #252927;
}

.visually-hidden {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip: rect(0 0 0 0);
}
</style>

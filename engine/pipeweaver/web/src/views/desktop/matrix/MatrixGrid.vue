<script>
import {get_device_by_id, getFullSourceList, getFullTargetList} from "@/app/util.js";
import {store} from "@/app/store.js";
import SendCell from "@/views/desktop/matrix/SendCell.vue";
import MixMeter from "@/views/desktop/matrix/MixMeter.vue";

// Source x mix grid. Each cell is a send: present (with dB, mute) or absent, which
// means the mix does not contain the source. Targets choose their mix on the channel strip.
export default {
  name: "MatrixGrid",
  components: {MixMeter, SendCell},

  methods: {
    getFullSourceList,

    getMixes() {
      return store.getProfile().mixes || [];
    },

    getSend(source, mix) {
      const sends = store.getProfile().sends || [];
      return sends.find(s => s.source === source && s.mix === mix);
    },

    targetsOf(mix) {
      return getFullTargetList(true)
        .filter(t => get_device_by_id(t.id).mix === mix)
        .map(t => t.name)
        .join(", ");
    },

    getColour(source, opacity = 0.1) {
      const colour = get_device_by_id(source.id).description.colour;
      return `rgba(${colour.red}, ${colour.green}, ${colour.blue}, ${opacity})`;
    }
  }
}
</script>

<template>
  <div class="matrix">
    <table>
      <thead>
      <tr>
        <th class="hidden">&nbsp;</th>
        <th :colspan="getFullSourceList(true).length">Sources</th>
      </tr>
      <tr class="subHeader">
        <th class="corner" scope="col">Mix</th>
        <th v-for="source in getFullSourceList(true)" :key="source.id" scope="col"
            :style="{
              background: `linear-gradient(to top, ${getColour(source)}, #1C242E)`,
              boxShadow: `inset 0 -3px 0 ${getColour(source, 1)}`,
            }">
          {{ source.name }}
        </th>
      </tr>
      </thead>
      <tbody>
      <tr v-for="mix of getMixes()" :key="mix.id">
        <th class="mix" scope="row">
          <div class="name">{{ mix.name }}</div>
          <div class="targets">{{ targetsOf(mix.id) || "No target plays this mix" }}</div>
          <MixMeter :mix_id="mix.id"/>
        </th>
        <SendCell v-for="source in getFullSourceList(true)" :key="source.id"
                  :mix="mix" :send="getSend(source.id, mix.id)" :source="source"/>
      </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.matrix {
  margin: auto;
  width: fit-content;
  padding-bottom: 10px;
}

table {
  border-spacing: 0;
}

th {
  font-weight: bold;
  padding: 10px;
  border: var(--border);
}

thead tr:not(.subHeader) th {
  text-transform: uppercase;
  color: var(--cyan);
  text-shadow: 0 0 4px var(--cyan);
  letter-spacing: 0.20em;
  background-color: transparent;
  border: none;
}

.hidden, .corner {
  background: transparent none;
}

.corner {
  color: #6e7676;
  text-align: left;
}

th.mix {
  text-align: left;
  min-width: 160px;
  background: #1C242E;
}

th.mix .targets {
  font-weight: normal;
  font-size: 11px;
  color: #6e7676;
}
</style>

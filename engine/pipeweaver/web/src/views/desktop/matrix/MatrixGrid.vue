<script>
import {get_device_by_id, getFullSourceList, getFullTargetList} from "@/app/util.js";
import {contents, goesInto, isSilent, reach, refusal, viaNote} from "@/app/nesting.js";
import {store} from "@/app/store.js";
import SendCell from "@/views/desktop/matrix/SendCell.vue";
import MixDialogs from "@/views/desktop/matrix/MixDialogs.vue";
import MixMeter from "@/views/desktop/matrix/MixMeter.vue";

// Source x mix grid. Each cell is a send: present (with dB, mute) or absent, which
// means the mix does not contain the source. The columns after the sources are the mixes
// themselves: a cell there sends that whole mix into the mix of the row. Targets choose their mix
// on the channel strip.
export default {
  name: "MatrixGrid",
  components: {MixDialogs, MixMeter, SendCell},

  computed: {
    contents() {
      return contents(store.getProfile());
    },

    audible() {
      return contents(store.getProfile(), true);
    },

    reach() {
      return reach(store.getProfile());
    },

    sources() {
      return getFullSourceList(true);
    },

    // The sends by what they connect: the grid asks for each cell.
    sends() {
      return new Map((store.getProfile().sends || []).map(s => [`${s.source} ${s.mix}`, s]));
    },

    mixSends() {
      return new Map((store.getProfile().submix_sends || []).map(s => [`${s.from} ${s.into}`, s]));
    }
  },

  methods: {

    // The mixes that can go into others: with one mix there is nothing to choose.
    getInnerMixes() {
      const mixes = this.getMixes();
      return mixes.length > 1 ? mixes : [];
    },

    getMixSend(from, into) {
      return this.mixSends.get(`${from} ${into}`);
    },

    // The cells of a mix's row for the other mixes: each with why it cannot go in, or null.
    getInnerCells(into) {
      return this.getInnerMixes().map(from => {
        const loops = from.id === into.id || this.reach.get(into.id)?.has(from.id);
        return {from, refused: loops ? refusal(store.getProfile(), from, into) : null};
      });
    },

    // The mixes through which the source gets into this one, besides its own send.
    sourceNote(source, mix) {
      const through = this.getMixes()
        .filter(m => this.getMixSend(m.id, mix.id) && this.contents.get(m.id)?.has(source.id))
        .map(m => ({
          name: m.name,
          audible: !isSilent(this.getMixSend(m.id, mix.id)) && this.audible.get(m.id).has(source.id),
        }));
      return viaNote(through, !!this.getSend(source.id, mix.id), this.audible.get(mix.id)?.get(source.id));
    },

    // The sources that this mix send brings to a mix that has them already.
    mixNote(from, into) {
      const send = this.getMixSend(from.id, into.id);
      if (!send || isSilent(send)) return "";
      const inner = this.audible.get(from.id);
      const outer = this.audible.get(into.id);
      const again = this.sources
        .filter(s => inner?.has(s.id) && outer?.get(s.id) > inner.get(s.id))
        .map(s => s.name);
      return again.length ? `${again.join(", ")}: in here more than once, so louder` : "";
    },

    addTitle(from, into) {
      const names = this.sources
        .filter(s => this.contents.get(from.id)?.has(s.id))
        .map(s => s.name);
      return `Send ${from.name} into ${into.name}`
        + (names.length ? `, with all that is in it: ${names.join(", ")}` : "");
    },

    getMixes() {
      return store.getProfile().mixes || [];
    },

    getSend(source, mix) {
      return this.sends.get(`${source} ${mix}`);
    },

    targetsOf(mix) {
      return getFullTargetList(true)
        .filter(t => get_device_by_id(t.id).mix === mix)
        .map(t => t.name)
        .join(", ");
    },

    // The targets that play the mix and the mixes it goes into.
    usersOf(mix) {
      const targets = this.targetsOf(mix);
      const outer = goesInto(store.getProfile(), mix);
      if (!outer) return targets || "No target plays this mix";
      return targets ? `${targets}; goes into ${outer}` : `Goes into ${outer}`;
    },

    // The focus is on the button of the deleted mix, or nowhere if its row has gone already.
    keepFocus(deleted) {
      const focused = document.activeElement;
      if (focused === document.body || focused.closest("tr")?.dataset.mix === deleted) {
        this.$refs.newMix.focus();
      }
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
        <th :colspan="sources.length">Sources</th>
        <th v-if="getInnerMixes().length" :colspan="getInnerMixes().length"
            title="Send a whole mix into another one">Mixes</th>
      </tr>
      <tr class="subHeader">
        <th class="corner" scope="col">Mix</th>
        <th v-for="source in sources" :key="source.id" scope="col"
            :style="{
              background: `linear-gradient(to top, ${getColour(source)}, #1C242E), #1C242E`,
              boxShadow: `inset 0 -3px 0 ${getColour(source, 1)}`,
            }">
          {{ source.name }}
        </th>
        <th v-for="(from, index) in getInnerMixes()" :key="from.id" :class="{first: index === 0}"
            class="inner" scope="col">
          {{ from.name }}
        </th>
      </tr>
      </thead>
      <tbody>
      <tr v-for="mix of getMixes()" :key="mix.id" :data-mix="mix.id">
        <th class="mix" scope="row">
          <div class="heading">
            <span class="name">{{ mix.name }}</span>
            <button :aria-label="`Rename ${mix.name}`" title="Rename this mix"
                    @click="e => $refs.dialogs.rename(mix, e)">
              <font-awesome-icon :icon="['fas', 'pen']"/>
            </button>
            <button :aria-label="`Delete ${mix.name}`" :disabled="targetsOf(mix.id) !== ''"
                    :title="targetsOf(mix.id) ? 'A target plays this mix: give it another mix first' : 'Delete this mix'"
                    @click="e => $refs.dialogs.remove(mix, e)">
              <font-awesome-icon :icon="['fas', 'xmark']"/>
            </button>
          </div>
          <div class="targets">{{ usersOf(mix.id) }}</div>
          <MixMeter :mix_id="mix.id"/>
        </th>
        <SendCell v-for="source in sources" :key="source.id"
                  :mix="mix" :note="sourceNote(source, mix)" :send="getSend(source.id, mix.id)"
                  :source="source"/>
        <template v-for="({from, refused}, index) in getInnerCells(mix)" :key="from.id">
          <td v-if="refused" :class="{first: index === 0}" :title="refused.reason" class="refused">
            {{ refused.text }}
          </td>
          <SendCell v-else :add-title="addTitle(from, mix)" :class="{first: index === 0}" :mix="mix"
                    :note="mixNote(from, mix)" :send="getMixSend(from.id, mix.id)" :source="from"
                    nested/>
        </template>
      </tr>
      </tbody>
    </table>
    <button ref="newMix" class="newMix" @click="e => $refs.dialogs.create(e)">
      <font-awesome-icon :icon="['fas', 'plus']"/>
      New mix
    </button>
    <MixDialogs ref="dialogs" @deleted="keepFocus" @focus-lost="$refs.newMix.focus()"/>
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

/* The mix names stay in view while the grid scrolls sideways. */
th.mix, th.corner {
  position: sticky;
  left: 0;
  z-index: 1;
}

/* And the column names while it scrolls down. */
.subHeader th {
  position: sticky;
  top: 0;
  z-index: 2;
}

.subHeader th.corner {
  background: var(--bg);
  z-index: 3;
}

th.mix {
  text-align: left;
  min-width: 160px;
  background: #1C242E;
}

th.inner {
  max-width: 140px;
  overflow-wrap: anywhere;
  background: #14303d;
  box-shadow: inset 0 -3px 0 var(--cyan);
}

/* Where the sources end and the mixes begin. */
th.first, td.first {
  border-left: 4px double var(--cyan);
}

td.refused {
  max-width: 120px;
  padding: 4px 6px;
  color: #6e7676;
  font-size: 11px;
  text-align: center;
  overflow-wrap: anywhere;
  border: var(--border);
  background: rgba(79, 215, 255, 0.05);
}

.heading {
  display: flex;
  gap: 4px;
  align-items: center;
}

.heading .name {
  flex: 1;
  margin-right: 8px;
}

button {
  padding: 2px 6px;
  color: #6e7676;
  background: transparent;
  border: 1px solid transparent;
  border-radius: 4px;
  cursor: pointer;
}

button:hover:not(:disabled), button:focus-visible {
  color: var(--cyan);
}

button:disabled {
  opacity: 0.35;
  cursor: not-allowed;
}

button.newMix {
  margin-top: 10px;
  padding: 6px 12px;
  color: #fff;
  border: var(--border);
}

th.mix .targets {
  font-weight: normal;
  font-size: 11px;
  color: #6e7676;
}

@media (max-width: 600px) {
  th.mix {
    min-width: 110px;
    max-width: 130px;
    padding: 6px;
    overflow-wrap: anywhere;
  }

  .heading {
    flex-wrap: wrap;
  }

  .heading .name {
    flex-basis: 100%;
  }
}
</style>

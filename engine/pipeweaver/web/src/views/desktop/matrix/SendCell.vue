<script>
import {websocket} from "@/app/sockets.js";
import {dbToPosition, formatDb, MAX_SEND_DB, MIN_SEND_DB, positionToDb} from "@/app/fader_law.js";

// One cell of the matrix: the send of one source, or of a whole mix, into one mix. Without a send
// the mix does not contain the source (mix-minus), or only through another mix, which `note` says;
// the cell offers to add one.
const TRAVEL = 1000;

export default {
  name: "SendCell",

  props: {
    // A source, or with `nested` a mix.
    source: {type: Object, required: true},
    nested: {type: Boolean, default: false},
    mix: {type: Object, required: true},
    // The profile's send, or undefined when the mix does not contain the source.
    send: {type: Object, required: false, default: undefined},
    // What else to know about this pair, such as another way the source takes.
    note: {type: String, default: ""},
    addTitle: {type: String, default: ""},
  },

  data() {
    return {
      localDb: 0,
      interacting: false,
      sending: false,
      pendingDb: null,
      // The daemon's reason for refusing this cell's last command, if it did.
      error: null,
    }
  },

  computed: {
    travel() {
      return TRAVEL;
    },
    position() {
      return Math.round(dbToPosition(this.localDb) * TRAVEL);
    },
    label() {
      return formatDb(this.localDb);
    },
    minDb() {
      return MIN_SEND_DB;
    },
    maxDb() {
      return MAX_SEND_DB;
    },
    description() {
      return `${this.source.name} in ${this.mix.name}`;
    }
  },

  watch: {
    // Follow changes from the daemon, except while the user drags this fader.
    'send.gain_db': function (value) {
      if (!this.interacting && value !== undefined) {
        this.localDb = value;
      }
    }
  },

  mounted() {
    if (this.send) {
      this.localDb = this.send.gain_db;
    }
  },

  methods: {
    // The commands for a source's send, such as AddSend, have the same arguments as those for a
    // mix, such as AddSubmixSend.
    sendCommand(before, after, ...values) {
      const name = before + (this.nested ? "SubmixSend" : "Send") + after;
      return this.command({[name]: [this.source.id, this.mix.id, ...values]});
    },

    // Send a command; a refusal is shown on the cell. Resolves to whether the
    // daemon accepted it.
    command(cmd) {
      return websocket.send_command(cmd).then(() => {
        this.error = null;
        return true;
      }, (reason) => {
        this.error = typeof reason === "string" ? reason : JSON.stringify(reason);
        return false;
      });
    },

    addSend() {
      // AddSend(source, mix, gain_db)
      this.sendCommand("Add", "", 0);
      this.localDb = 0;
    },

    removeSend() {
      // RemoveSend(source, mix)
      this.sendCommand("Remove", "");
    },

    toggleMute() {
      // SetSendMute(source, mix, muted)
      this.sendCommand("Set", "Mute", !this.send.muted);
    },

    // Send at most one gain change at a time; the latest value wins.
    setGain(db) {
      this.localDb = db;
      if (this.sending) {
        this.pendingDb = db;
        return;
      }
      this.sending = true;
      // SetSendGain(source, mix, gain_db)
      this.sendCommand("Set", "Gain", db).then((accepted) => {
        this.sending = false;
        if (this.pendingDb !== null) {
          const next = this.pendingDb;
          this.pendingDb = null;
          this.setGain(next);
        } else if (!accepted && this.send) {
          // Show the gain the daemon kept, not the refused one.
          this.localDb = this.send.gain_db;
        }
      });
    },

    faderInput(e) {
      this.interacting = true;
      this.setGain(positionToDb(parseInt(e.target.value) / TRAVEL));
    },

    faderChange(e) {
      this.setGain(positionToDb(parseInt(e.target.value) / TRAVEL));
      this.interacting = false;
    },

    resetToUnity() {
      this.setGain(0);
    },

    numberChange(e) {
      const value = parseFloat(e.target.value);
      if (Number.isNaN(value)) {
        e.target.value = this.localDb;
        return;
      }
      this.setGain(Math.min(MAX_SEND_DB, Math.max(MIN_SEND_DB, value)));
    }
  }
}
</script>

<template>
  <td v-if="!send" :class="{nested}" class="absent">
    <button :aria-label="`Add ${description}`" :title="addTitle || `Add ${source.name} to ${mix.name}`"
            class="add" @click="addSend">
      <font-awesome-icon :icon="['fas', 'plus']"/>
    </button>
    <div v-if="note" class="note">{{ note }}</div>
    <div v-if="error" class="error" role="alert">{{ error }}</div>
  </td>
  <td v-else :class="{muted: send.muted, nested}" class="present">
    <input :aria-label="`${description}, ${label} dB`" :max="travel" :value="position"
           class="fader" min="0" step="1" title="Double-click for 0 dB" type="range"
           @change="faderChange" @dblclick="resetToUnity" @input="faderInput"/>
    <div class="controls">
      <input :aria-label="`${description} in dB`" :max="maxDb" :min="minDb" :value="localDb"
             class="db" step="0.5" type="number" @change="numberChange"/>
      <button :aria-label="`${send.muted ? 'Unmute' : 'Mute'} ${description}`"
              :aria-pressed="send.muted" :class="{active: send.muted}" class="mute"
              title="Mute this send" @click="toggleMute">M
      </button>
      <button :aria-label="`Remove ${description}`" class="remove"
              :title="`Take ${source.name} out of ${mix.name}`"
              @click="removeSend">
        <font-awesome-icon :icon="['fas', 'xmark']"/>
      </button>
    </div>
    <div v-if="note" class="note">{{ note }}</div>
    <div v-if="error" class="error" role="alert">{{ error }}</div>
  </td>
</template>

<style scoped>
td {
  padding: 4px 6px;
  border: var(--border);
  background: var(--mix-button-background);
  text-align: center;
  min-width: 120px;
}

/* Most mixes go into no other mix: their columns stay narrow. */
td.nested {
  background: rgba(79, 215, 255, 0.05);
}

td.nested.absent {
  min-width: 56px;
}

td.absent:hover {
  background: var(--mix-button-muted);
}

td.muted .fader, td.muted .db {
  opacity: 0.4;
}

button {
  background: transparent;
  color: #fff;
  border: var(--border);
  border-radius: 4px;
  cursor: pointer;
  padding: 2px 6px;
}

button.add {
  width: 100%;
  min-height: 28px;
  border: none;
  color: #6e7676;
  font-size: 16px;
}

button.add:hover {
  color: var(--cyan);
}

button.mute.active {
  background: #c33;
  border-color: #c33;
}

.fader {
  width: 100%;
  accent-color: var(--cyan);
}

.controls {
  display: flex;
  gap: 4px;
  justify-content: center;
  align-items: center;
}

.note {
  max-width: 140px;
  margin: 2px auto 0;
  color: #9fb4c8;
  font-size: 11px;
  white-space: normal;
  overflow-wrap: anywhere;
}

.error {
  margin-top: 4px;
  color: #f66;
  font-size: 11px;
  white-space: normal;
}

.db {
  width: 56px;
  background: transparent;
  color: #fff;
  border: var(--border);
  border-radius: 4px;
  text-align: right;
}
</style>

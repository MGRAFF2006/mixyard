<script>
import {markRaw} from "vue";
import {goesInto} from "@/app/nesting.js";
import {store} from "@/app/store.js";
import {websocket} from "@/app/sockets.js";
import ModalOverlay from "@/views/desktop/components/ModalOverlay.vue";

// The dialogs that create, rename and delete a mix. The daemon checks the request (name taken,
// too many mixes, mix in use); its answer is shown and the dialog stays open.
export default {
  name: "MixDialogs",
  components: {ModalOverlay},
  emits: ["deleted", "focus-lost"],

  data() {
    return {
      // Id and name, when the dialog opened, of the mix being renamed or deleted; null while
      // creating one. A copy: a status update can turn the object in the store into another mix.
      mix: null,
      name: "",
      error: null,
      busy: false,
      // The button that opened the dialog: its mix can be deleted or used elsewhere meanwhile.
      button: null,
      // Counts the times a dialog opened, so a late answer cannot act on the next one.
      opened: 0,
    }
  },

  methods: {
    goesInto(mix) {
      return goesInto(store.getProfile(), mix.id);
    },

    create(e) {
      this.open(this.$refs.nameModal, null, "", this.$refs.nameInput, e);
    },

    rename(mix, e) {
      this.open(this.$refs.nameModal, mix, mix.name, this.$refs.nameInput, e);
    },

    remove(mix, e) {
      this.open(this.$refs.deleteModal, mix, "", this.$refs.keepButton, e);
    },

    open(modal, mix, name, focus, e) {
      this.mix = mix && {id: mix.id, name: mix.name};
      this.name = name;
      this.error = null;
      this.busy = false;
      this.opened++;
      this.button = markRaw(e.currentTarget);
      modal.openModal(focus, this.button);
    },

    closed() {
      if (!this.button.isConnected || this.button.disabled) this.$emit("focus-lost");
    },

    submitName() {
      const name = this.name.trim();
      if (!name) return;
      // RenameMix(Ulid, String), CreateMix(String)
      this.send(this.$refs.nameModal, this.mix ? {"RenameMix": [this.mix.id, name]} : {"CreateMix": name});
    },

    submitDelete() {
      // DeleteMix(Ulid)
      this.send(this.$refs.deleteModal, {"DeleteMix": this.mix.id}, () => this.$emit("deleted", this.mix.id));
    },

    send(modal, command, done) {
      // The buttons stay enabled: disabling the focused one would lose the focus, and Escape.
      if (this.busy) return;
      this.busy = true;
      this.error = null;
      const opened = this.opened;
      websocket.send_command(command).then(() => {
        if (opened !== this.opened) return;
        // Not if it was closed meanwhile (Escape).
        if (modal.isOpen()) modal.closeModal();
        done?.();
      }, reason => {
        if (opened === this.opened) {
          this.error = typeof reason === "string" ? reason : JSON.stringify(reason);
        }
      }).finally(() => {
        if (opened === this.opened) this.busy = false;
      });
    },
  }
}
</script>

<template>
  <ModalOverlay id="mix_name" ref="nameModal" @modal-close="closed" @backdrop-click="$refs.nameModal.closeModal()">
    <template #title>{{ mix ? `Rename ${mix.name}` : "New mix" }}</template>

    <div class="content">
      <label for="mix_name_input">Name</label>
      <input id="mix_name_input" ref="nameInput" v-model="name" maxlength="64" type="text"
             @keydown.enter="submitName"/>
      <p v-if="!mix">The new mix is empty. Add sources to it here, then choose it on the strip of
        each output that should play it.</p>
      <div v-if="error" class="error" role="alert">{{ error }}</div>
    </div>

    <template #footer>
      <button @click="$refs.nameModal.closeModal()">Cancel</button>
      <button :disabled="!name.trim()" @click="submitName">{{ mix ? "Rename" : "Create" }}</button>
    </template>
  </ModalOverlay>

  <ModalOverlay id="mix_delete" ref="deleteModal" @modal-close="closed" @backdrop-click="$refs.deleteModal.closeModal()">
    <template #title>Delete {{ mix?.name }}</template>

    <div class="content">
      Delete this mix with its send levels? Mute buttons set to mute only this mix are released.
      <p v-if="mix && goesInto(mix)">It also goes into {{ goesInto(mix) }}: what it brings is gone from there too.</p>
      <div v-if="error" class="error" role="alert">{{ error }}</div>
    </div>

    <template #footer>
      <button ref="keepButton" @click="$refs.deleteModal.closeModal()">Keep</button>
      <button @click="submitDelete">Delete</button>
    </template>
  </ModalOverlay>
</template>

<style scoped>
.content {
  text-align: left;
  font-weight: normal;
}

label {
  display: block;
  margin-bottom: 6px;
}

input {
  box-sizing: border-box;
  width: 100%;
  padding: 5px;
  color: #fff;
  background-color: #2d3230;
  border: 1px solid #666;
  outline: none;
}

input:focus {
  border-color: #4a90d9;
}

p {
  margin: 10px 0 0;
  color: #a0a8a8;
}

.error {
  margin-top: 8px;
  color: #ff9b9b;
}

button {
  margin-left: 10px;
  padding: 4px 25px;
  color: #fff;
  background-color: #353937;
  border: 1px solid #2a2e2d;
  cursor: pointer;
}

button:hover {
  background-color: #737775;
}

button:focus {
  border-color: #4a90d9;
}

button:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
</style>

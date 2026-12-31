<script>
// Mixyard: the devices from before the start. Asks once for all of them, says what keeps one from
// coming back, and names those that are in use without a question.
import {websocket} from "@/app/sockets.js";
import {store} from "@/app/store.js";
import {byThemselvesText, key, notice, resume, resumeProblems, waitingText, withdraw} from "@/app/known_devices.js";

export default {
  name: "KnownDevices",

  data() {
    return {later: new Set(), busy: false};
  },

  computed: {
    notice() {
      return notice(store.getAudio().known_devices, this.later);
    },

    byThemselves() {
      return byThemselvesText(this.notice.byThemselves);
    },
  },

  methods: {
    key,
    waitingText,

    send(command) {
      this.busy = true;
      const devices = store.getAudio().known_devices;
      websocket.send_command(command)
        .then(answer => {
          const problems = resumeProblems(answer, devices);
          if (problems) alert(problems);
        })
        .catch(error => alert(`${error}`))
        .finally(() => this.busy = false);
    },

    use(devices) {
      this.send(resume(devices));
    },

    forget({direction, name}) {
      this.send(withdraw(direction, name));
    },

    putOff(devices) {
      devices.forEach(known => this.later.add(key(known)));
    },
  },
}
</script>

<template>
  <section v-if="notice.waiting.length || notice.others.length || byThemselves"
           aria-label="Devices from before the start" class="known">
    <div v-if="notice.waiting.length" class="row question" role="status">
      <span class="text">
        <b>Use the same {{ notice.waiting.length > 1 ? "devices" : "device" }} as last time?</b>
        <span v-for="known in notice.waiting" :key="key(known)" class="device">{{ waitingText(known) }}</span>
      </span>
      <button :disabled="busy" class="use" @click="use(notice.waiting)">Use again</button>
      <button @click="putOff(notice.waiting)">Not now</button>
    </div>
    <div v-for="{known, text, usable} in notice.others" :key="key(known)" class="row">
      <span class="text">{{ text }}</span>
      <button v-if="usable" :disabled="busy" @click="use([known])">Use this one</button>
      <button :disabled="busy" title="Mixyard does not use it again until you attach and allow it"
              @click="forget(known)">Forget</button>
      <button aria-label="Hide" title="Hide until this page is loaded again" @click="putOff([known])">
        <font-awesome-icon :icon="['fas', 'xmark']"/>
      </button>
    </div>
    <div v-if="byThemselves" class="row quiet">{{ byThemselves }}</div>
  </section>
</template>

<style scoped>
.known {
  flex-shrink: 0;
  text-align: left;
  border-bottom: var(--border);
}

.row {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 8px;
  align-items: center;
  padding: 5px 10px;
  font-size: 13px;
}

.question {
  padding: 8px 10px;
  font-size: 14px;
  background: #14303d;
}

.text {
  flex: 1 1 260px;
}

.device {
  display: inline-block;
  margin-left: 12px;
}

.quiet {
  font-size: 12px;
  color: #9ca3a0;
}

button {
  padding: 4px 12px;
  color: #fff;
  background: transparent;
  border: var(--border);
  border-radius: 4px;
  cursor: pointer;
}

button:hover:not(:disabled), button:focus-visible {
  color: var(--cyan);
}

button:disabled {
  opacity: 0.4;
}

button.use {
  font-weight: bold;
  border-color: var(--cyan);
}
</style>

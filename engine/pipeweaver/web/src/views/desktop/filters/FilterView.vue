<script>
import ModalOverlay from "@/views/desktop/components/ModalOverlay.vue";
import GenericLV2 from "@/views/desktop/filters/filter/GenericLV2.vue";
import {DeviceType, get_device_by_id, get_device_type} from "@/app/util.js";
import {websocket} from "@/app/sockets.js";
import {store} from "@/app/store.js";
import FilterListItem from "@/views/desktop/filters/FilterListItem.vue";
import {Sortable} from "@shopify/draggable";
import AddFilterModal from "@/views/desktop/filters/AddFilterModal.vue";
import EffectsFilter from "@/views/desktop/filters/filter/effects/EffectsFilter.vue";
import GainFilter from "@/views/desktop/filters/filter/gain/GainFilter.vue";
import BleepFilter from "@/views/desktop/filters/filter/bleep/BleepFilter.vue";
import NoiseReductionFilter from "@/views/desktop/filters/filter/noise_reduction/RNNoise.vue";
import {setFilterValue} from "@/app/filters.js";

const INTERNAL_SCALE = 0.8;

export default {
  name: "FilterView",
  components: {
    AddFilterModal,
    FilterListItem,
    ModalOverlay,
    BleepFilter,
    EffectsFilter,
    GainFilter,
    NoiseReductionFilter,
    GenericLV2
  },
  props: {
    id: {type: String, required: true}
  },

  data() {
    return {
      activeFilter: undefined,
      shown: false,
      problem: undefined,
      // Mixyard: what the daemon can run. LV2 plugins are not offered: their host is not built
      // (#177). One from an older profile still shows, with the reason it does not run.
      pluginComponents: {
        "Effects": {
          type: "PWV",
          display: "Effects",
          description: "Gain, low cut, gate, equalizer, compressor, delay and limiter",
          component: "EffectsFilter",
        },
        "RNNoise": {
          type: "PWV",
          display: "Noise Reduction",
          description: "Takes keyboard, fan and street noise out of a voice",
          component: "NoiseReductionFilter",
        },
        "Gain": {
          type: "PWV",
          display: "Gain",
          description: "Louder or quieter, before or after other filters",
          component: "GainFilter",
        },
        "Bleep": {
          type: "PWV",
          display: "Bleep",
          description: "Replaces the sound with a tone",
          component: "BleepFilter",
        },
      },
      // Fallback component for each filter type
      fallbackComponents: {
        'LV2': 'GenericLV2',
      }
    }
  },

  methods: {
    setup_draggable() {
      if (this.draggable) {
        this.draggable.destroy();
        this.draggable = null;
      }

      const container = this.$refs.filters;
      const draggable = new Sortable(container, {
        draggable: '.filter-item',
        handle: '.filter-drag-handle',
        delay: 0,

        mirror: {
          xAxis: false,
          yAxis: false,
          constrainDimensions: true,
        },
      });

      draggable.on('drag:start', (event) => {
        event.source.dataset.originalLeft = event.source.getBoundingClientRect().left.toString();
        this.draggedId = event.source.dataset.id;
      })

      draggable.on('mirror:created', (event) => {
        event.source.classList.add('drag-placeholder');
        event.mirror.classList.add('custom-mirror');
        document.body.classList.add('dragging');
      });

      draggable.on('drag:move', (event) => {
        const mirror = document.querySelector('.draggable-mirror');
        const placeholder = document.querySelector('.drag-placeholder');

        if (!mirror || !placeholder) return;
        let positionX = placeholder.getBoundingClientRect().left;
        let positionY = placeholder.getBoundingClientRect().top;

        mirror.style.transform = `translate3d(${positionX}px, ${positionY}px, 0px) scale(${INTERNAL_SCALE})`;
        if (!mirror.classList.contains("custom-mirror-small")) {
          mirror.classList.add("custom-mirror-small");
        }
      });

      draggable.on('drag:stop', (event) => {
        const mirror = document.querySelector('.draggable-mirror');
        const dev_id = event.source.dataset.id;
        if (mirror) {
          // Clone the mirror to keep visible after drag ends
          const clone = mirror.cloneNode(true);
          clone.style.cssText = mirror.style.cssText;

          // Do not let Shopify Draggable clean up our restore clone.
          clone.classList.remove('draggable-mirror');
          clone.classList.remove('drag-placeholder');
          clone.classList.add('restore-mirror');

          const appRoot = document.getElementById('app');
          appRoot.appendChild(clone);

          const placeholder = document.querySelector('.drag-placeholder');
          if (!placeholder) return;

          let localX = event.source.getBoundingClientRect().left;
          let localY = event.source.getBoundingClientRect().top;

          // Animate back on the next frame so the browser sees a real transition.
          requestAnimationFrame(() => {
            clone.style.transform = `translate3d(${localX}px, ${localY}px, 0px) scale(1)`;
          });

          // Remove the cursor drag icon
          document.body.classList.remove('dragging');

          console.log("Dragged: " + dev_id);

          // Forcibly re-add the placeholder class to the target location
          let ref = this.$refs[dev_id][0];
          console.log(ref);
          this.draggedId = dev_id;

          // Wait (literally) 2ticks for Vue to internally reorganise and redraw it's DOM
          this.$nextTick(() => {
            // Set the 'placeholder' class back on the original ref to keep it invisible while
            // the restore animation plays.
            ref.$el.classList.add('drag-placeholder');
          });

          // Wait for 300ms for the transform to complete
          setTimeout(() => {
            this.draggedId = null;
            clone.remove()

            let ref = this.$refs[dev_id][0];
            ref.$el.classList.remove('drag-placeholder')
          }, 300);
        }


        // Wait for the DOM to settle before we update PipeWeaver
        this.$nextTick(() => {
          const id = event.source.dataset.id;

          // Grab the list children, then map the order
          const children = Array.from(this.$refs.filters.children);
          const newOrder = children.map(el => el.dataset.id);

          // Locate the 'new' index of this item
          const newIndex = newOrder.indexOf(id);

          // MoveFilter(Ulid, usize),
          let command = {
            "MoveFilter": [id, newIndex]
          }
          websocket.send_command(command);
        })

      })
      this.draggable = draggable;
    },


    getFilterState(id) {
      if (store.getAudio().filter_config[id] === undefined) {
        console.error("Filter State Missing: " + id);
        return {state: "ERROR", message: null};
      }

      const state = store.getAudio().filter_config[id].state;

      if (state['FeatureMissing'] !== undefined) {
        return {state: "FeatureMissing", message: state['FeatureMissing']};
      }

      if (state['Error'] !== undefined) {
        return {state: "Error", message: state['Error']};
      }

      return {state: state, message: null};
    },

    show(event) {
      // Mixyard: straight to the effects, or to what else the channel has.
      const effects = this.filters.find(f => this.getFilterInfo(f).identifier === "Effects");
      const first = effects ?? this.filters[0];
      if (this.activeFilter === undefined && first) this.setActiveFilter(first);
      this.shown = true;
      this.$refs.filterModal.openModal(undefined, event?.currentTarget ?? undefined);
    },

    getName() {
      let device = get_device_by_id(this.id);
      return device.description.name;
    },

    addFilter(type, plugin) {
      let key = "plugin_type";
      if (type === "LV2") {
        key = "plugin_uri";
      }

      let command = {
        "AddFilterToNode": [this.id, {
          "filter": {
            [type]: {
              [key]: plugin,
              "values": {}
            }
          }
        }]
      };
      this.problem = undefined;
      this.adding = plugin;
      websocket.send_command(command).catch(error => this.problem = `${error}`);
    },

    startWith(preset) {
      this.problem = undefined;
      websocket.send_command({"SetEffectPreset": [this.id, preset.id]})
        .catch(error => this.problem = `${error}`);
    },

    removeFilter(filter) {
      const {id} = this.getFilterInfo(filter);

      if (this.activeFilter?.id === id) {
        this.activeFilter = undefined;
      }

      websocket.send_command({
        RemoveFilter: id
      });
    },

    setActiveFilter(filter) {
      this.activeFilter = this.getFilterInfo(filter);
    },

    setFilterEnabled(filter, enabled) {
      let config = store.getAudio().filter_config[filter.id];
      if (this.pluginComponents[config.identifier]) {
        let enable_symbol = this.pluginComponents[config.identifier].enable_symbol || "enabled";
        let enable_invert = this.pluginComponents[config.identifier].enable_invert || false;

        let set_enabled = enabled;
        if (enable_invert) {
          set_enabled = !enabled;
        }

        setFilterValue(filter.id, enable_symbol, set_enabled);
      }
    },

    getFilters() {
      let device = get_device_by_id(this.id);
      return device.filters;
    },

    getFilterInfo(filter) {
      if (filter.filter['LV2']) {
        return {
          id: filter.id,
          type: 'LV2',
          identifier: filter.filter['LV2'].plugin_uri,
        };
      }
      if (filter.filter["PWV"]) {
        return {
          id: filter.id,
          type: 'PWV',
          identifier: filter.filter["PWV"].plugin_type,
        }
      }
    },

    getFilterName(filter) {
      let id = this.getFilterInfo(filter).id;
      if (store.getAudio().filter_config[id] === undefined) {
        return "Unknown Filter";
      }

      if (this.pluginComponents[store.getAudio().filter_config[id].identifier]) {
        return this.pluginComponents[store.getAudio().filter_config[id].identifier].display;
      }

      return store.getAudio().filter_config[id].name;
    },

    getFilterPageComponent(identifier, filterType) {
      // First try to find a specific component for this plugin URI
      if (this.pluginComponents[identifier]) {
        return this.pluginComponents[identifier].component;
      }

      // Fall back to generic component for this filter type
      return this.fallbackComponents[filterType] || null;
    }
  },

  mounted() {
    this.setup_draggable();
  },

  beforeUnmount() {
    if (this.draggable) {
      this.draggable.destroy();
      this.draggable = null;
    }
  },

  computed: {
    hasEffects() {
      return this.filters.some(f => this.getFilterInfo(f).identifier === "Effects");
    },

    // One effects rack per channel.
    offered() {
      return Object.fromEntries(Object.entries(this.pluginComponents)
        .filter(([name]) => name !== "Effects" || !this.hasEffects));
    },

    starters() {
      const microphone = get_device_type(this.id) === DeviceType.PhysicalSource;
      return (store.getAudio().effect_presets ?? []).filter(p => p.microphone === microphone);
    },

    filters() {
      const device = get_device_by_id(this.id);
      return device?.filters || [];
    },

    filterIds() {
      return this.filters.map(f => this.getFilterInfo(f).id);
    },

    currentFilterPageComponent() {
      if (!this.activeFilter) return null;
      return this.getFilterPageComponent(this.activeFilter.identifier, this.activeFilter.type);
    },

    filterState() {
      if (!this.activeFilter) {
        return {state: null, message: null};
      }
      return this.getFilterState(this.activeFilter.id);
    },

    // Label for the action dock's left side, e.g. "Using Calf" / "Using LSP Plugins" -
    // mirrors EasyEffects' own footer text naming which plugin package provides the effect.
    pluginPackageLabel() {
      const uri = this.activeFilter?.identifier || '';

      if (uri.startsWith('http://calf.sourceforge.net')) return 'Calf';
      if (uri.startsWith('http://lsp-plug.in')) return 'LSP Plugins';
      if (uri.startsWith('urn:zamaudio')) return 'ZamAudio';
      return 'LV2';
    },

    filterItems() {
      return this.getFilters().map(filter => {

        // Ok, lets try and find this filter's config
        let config = store.getAudio().filter_config[filter.id];
        let enabled = undefined;

        if (this.pluginComponents[config.identifier]) {
          let enable_symbol = this.pluginComponents[config.identifier].enable_symbol || "enabled";
          let enable_invert = this.pluginComponents[config.identifier].enable_invert || false;

          let param = config.parameters.find(p => p.symbol === enable_symbol);
          if (param !== undefined && param.value['Bool'] !== undefined) {
            enabled = param.value['Bool'];
            if (enable_invert) {
              enabled = !enabled;
            }
          } else {
            console.warn("Filter " + config.identifier + " does not have a boolean parameter named " + enable_symbol);
            console.debug(config.parameters);
          }
        }

        const info = this.getFilterInfo(filter);
        return {
          filter,
          info,
          id: info.id,
          name: this.getFilterName(filter),
          enabled,
        };
      });
    }
  },

  watch: {
    filterIds(newIds, oldIds) {
      // Removed, perhaps in another window or on the command line.
      if (this.activeFilter && !newIds.includes(this.activeFilter.id)) this.activeFilter = undefined;
      if (!oldIds) return;

      const addedId = newIds.find(id => !oldIds.includes(id));
      if (!addedId) return;

      const filter = this.filters.find(
        f => this.getFilterInfo(f).id === addedId
      );

      if (filter) {
        this.setActiveFilter(filter);
        // Noise has to go before a compressor makes it louder.
        const info = this.getFilterInfo(filter);
        if (this.adding === "RNNoise" && info.identifier === "RNNoise" && newIds[0] !== addedId) {
          websocket.send_command({"MoveFilter": [addedId, 0]});
        }
        this.adding = undefined;
      }
    }
  },

}
</script>

<template>
  <ModalOverlay body-padding="0" :show_footer="false" ref="filterModal" id="filterViewModal"
                fullWindow window-padding="min(32px, 2vw)" @modal-close="shown = false">
    <template v-slot:title>Effects: {{ getName() }}</template>
    <template v-slot:default>
      <AddFilterModal ref="addFilterModal" :filters="offered" @select="addFilter"/>

      <div class="filter-wrapper">
        <div class="filter-list">
          <button ref="add" class="add-filter" @click="$refs.addFilterModal.open($refs.add)">
            Add {{ filters.length === 0 ? "a" : "another" }} filter
          </button>

          <div ref="filters">
            <FilterListItem
              v-for="item in filterItems"
              :key="item.id"
              :ref="item.id"
              :data-id="item.id"
              :filter="item.filter"
              :filter-info="item.info"
              :filter-name="item.name"
              :filter-enabled="item.enabled"
              :active="item.id === activeFilter?.id"
              @select="setActiveFilter"
              @remove="removeFilter"
              @enable="setFilterEnabled"
            />
          </div>
        </div>

        <div class="filter-content-pane">
          <div class="filter-scroll-area">
            <div v-if="activeFilter === undefined" class="filter-page empty-state">
              <template v-if="hasEffects">
                <h3>No filter selected</h3>
                <p>Select one from the list or add another.</p>
              </template>
              <template v-else>
                <h3>Choose a sound for {{ getName() }}</h3>
                <p>You can change every detail afterwards, and compare with and without.</p>
                <div class="starters">
                  <button v-for="preset of starters" :key="preset.id" @click="startWith(preset)">
                    <b>{{ preset.name }}</b>
                    <span>{{ preset.description }}</span>
                  </button>
                  <button @click="addFilter('PWV', 'Effects')">
                    <b>From scratch</b>
                    <span>Everything off, to set up yourself.</span>
                  </button>
                </div>
              </template>
              <p v-if="problem" role="alert" class="problem">{{ problem }}</p>
            </div>

            <div v-else class="filter-running-wrap">
              <div v-if="filterState.state === 'Running' && shown" class="filter-running-wrap">
                <component
                  :is="currentFilterPageComponent"
                  :filter-id="activeFilter.id"
                  :filter-type="activeFilter.identifier"
                  :device-id="id"
                />
              </div>

              <!-- Error states -->
              <div v-else-if="!shown"/>
              <div v-else-if="filterState.state === 'NotFound'" class="error-state">
                This plugin was not found on your system.
              </div>
              <div v-else-if="filterState.state === 'NotCompatible'" class="error-state">
                This plugin is not compatible with Mixyard
              </div>
              <div v-else-if="filterState.state === 'FeatureMissing'" class="error-state">
                This version of Mixyard does not run {{ filterState.message.toUpperCase() }} plugins.
                The filter is skipped. You can remove it.
              </div>
              <div v-else-if="filterState.state === 'Error'" class="error-state">
                Error: {{ filterState.message }}
              </div>
              <div v-else class="error-state">
                Internal Mixyard Error!
              </div>
            </div>
          </div>

          <!-- Display the Plugin Source, and any helper actions -->
          <div v-if="activeFilter?.type === 'LV2'" class="filter-action-dock">
            <div class="dock-source">
              <template v-if="activeFilter">Using <strong>{{ pluginPackageLabel }}</strong>
              </template>
            </div>
          </div>
        </div>
      </div>
    </template>
  </ModalOverlay>
</template>

<style scoped>
.filter-wrapper {
  height: 100%;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

.filter-list {
  flex: 0 0 190px;
  display: flex;
  flex-direction: column;
  background: #1e2221;
  border-right: 1px solid #3b403f;
  overflow: hidden;
}

.filter-list > div:last-child {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.filter-list > div:last-child::-webkit-scrollbar {
  width: 8px;
}

.filter-list > div:last-child::-webkit-scrollbar-thumb {
  background: #555;
  border-radius: 8px;
}

@media (max-width: 760px) {
  .filter-wrapper {
    flex-direction: column;
  }

  .filter-wrapper .filter-list {
    flex: 0 0 auto;
    max-height: 30%;
    overflow-y: auto;
  }
}

.add-filter {
  font: inherit;
  color: inherit;
  border: 0;
  flex-shrink: 0;
  margin: 0;
  padding: 10px;
  background: #252a29;
  border-bottom: 1px solid #3b403f;
  cursor: pointer;
  text-align: center;
}

.add-filter:hover {
  background: #353a39;
}

/* Right side filter editor */
.filter-content-pane {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.filter-scroll-area {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.filter-scroll-area::-webkit-scrollbar {
  width: 10px;
}

.filter-scroll-area::-webkit-scrollbar-thumb {
  background: #555;
  border-radius: 10px;
}

/* Lets a filter component (e.g. the Equaliser) opt into filling all available height
   instead of just being however tall its content naturally is - height:100% needs an
   unbroken chain of definite heights down from .filter-scroll-area to resolve against. */
.filter-running-wrap {
  height: 100%;
}

.filter-action-dock {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 14px;
  background: #1e2221;
  border-top: 1px solid #3b403f;
}

.dock-source {
  flex-shrink: 0;
  color: #999;
  font-size: 0.9em;
}

.dock-source strong {
  color: #ddd;
}

/* Empty/error screens */
.empty-state,
.error-state {
  display: flex;
  flex-direction: column;
  justify-content: center;
  align-items: center;
  padding: 40px;
  text-align: center;
  color: #888;
}

.empty-state h3 {
  color: #ddd;
  margin-bottom: 8px;
}

.starters {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
  gap: 12px;
  width: 100%;
  max-width: 900px;
  margin-top: 16px;
}

.starters button {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 16px;
  text-align: left;
  font: inherit;
  line-height: 1.4;
  color: #97a3b1;
  background: var(--mix-button-background);
  border: var(--border);
  border-radius: 4px;
  cursor: pointer;
}

.starters button:hover, .starters button:focus-visible {
  border-color: var(--cyan);
}

.starters b {
  color: #ddd;
  font-size: 1.15em;
}

.problem {
  color: var(--orange);
}

/* Drag handler, DO NOT CHANGE ANYTHING BELOW THIS LINE! */
.drag-placeholder {
  position: relative;
}

.drag-placeholder > * {
  visibility: hidden;
}

.drag-placeholder::before {
  content: '';
  position: absolute;
  inset: 0;
  border: 2px dashed #666666;
  pointer-events: none;
}

/* Some minor styling to the mirror */
.custom-mirror {
  position: fixed !important;
  pointer-events: none;
  opacity: 0.6;
}

.custom-mirror-small {
  transition: all 0.3s;

  transform-origin: center center !important;
  will-change: transform;
}

.restore-mirror {
  position: fixed !important;
  pointer-events: none;
  opacity: 0.6;
  z-index: 9999;
  transition: transform 0.3s;
  transform-origin: center center !important;
  will-change: transform;
}

/* Some minor styling to the mirror */
.custom-mirror {
  position: fixed !important;
  pointer-events: none;
  opacity: 0.6;
}
</style>

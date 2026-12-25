use crate::registry::PipewireRegistry;
use crate::store::{Store, create_port_link};
use crate::{DeviceRoute, MediaClass, PWReceiver, PipewireStop};
use crate::{
    FilterProperties, FilterProperty, FilterValue, LinkType, MatrixProperties, MatrixSpec,
    MatrixSyncRequest, NodeProperties, NodeTarget, PipewireInternalMessage, PipewireReceiver,
};
use anyhow::Result;
use anyhow::{anyhow, bail};
use log::{debug, error, info, warn};
use pipewire::core::{CoreRc, Listener};
use pipewire::keys::MEDIA_CATEGORY;
use pipewire::properties::properties;
use pipewire::registry::RegistryRc;

use oneshot::Sender;

use pipewire::context;
use pipewire::main_loop::MainLoopRc;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use ulid::Ulid;

/// Mixyard: writing `target.node` / `target.object` for a stream makes WirePlumber remember it
/// across restarts, so the engine does not write them at all in this version.
const ALLOW_STREAM_TARGET_WRITES: bool = false;
/// Mixyard: the engine never changes the system's default devices (`default.configured.*`).
/// The daemon gates its only caller too; this keeps a future caller from writing them.
const ALLOW_DEFAULT_DEVICE_WRITES: bool = false;

/// How often the main loop services the matrix (frees returned cores,
/// follows rate changes, retries commands a full ring held back).
const MATRIX_TICK: Duration = Duration::from_millis(20);
/// How often the main loop applies the foreign-link rules after the graph changed. A link
/// that closes a feedback loop through Mixyard is gone within about this long.
const FOREIGN_LINK_TICK: Duration = Duration::from_millis(50);

struct PipewireManager {
    core: CoreRc,
    registry: PipewireRegistry,

    store: Rc<RefCell<Store>>,
    mainloop: MainLoopRc,

    _core_listener: Option<Listener>,
    matrix_timer_started: bool,
}

impl PipewireManager {
    pub fn new(
        core: CoreRc,
        mainloop: MainLoopRc,
        registry: RegistryRc,
        callback_tx: mpsc::Sender<PipewireReceiver>,
    ) -> Self {
        let store = Rc::new(RefCell::new(Store::new(callback_tx.clone())));
        let registry = PipewireRegistry::new(registry, store.clone(), core.clone());

        Self {
            core,
            registry,
            store,

            mainloop,
            _core_listener: None,
            matrix_timer_started: false,
        }
    }

    pub fn create_core_listener(this: &Rc<RefCell<Self>>) {
        let (core, store, mainloop) = {
            let this_ref = this.borrow();
            (
                this_ref.core.clone(),
                this_ref.store.clone(),
                this_ref.mainloop.clone(),
            )
        };

        let done_store = Rc::downgrade(&store);
        let done_mainloop = mainloop.downgrade();
        let done_core = core.clone();
        let done_link_store = Rc::downgrade(&store);

        let core_listener = core
            .add_listener_local()
            .done(move |_id, seq| {
                let Some(store_rc) = done_store.upgrade() else {
                    return;
                };

                let mut store_ref = store_rc.borrow_mut();
                // Mixyard: link failures the link listeners recorded.
                store_ref.drain_failed_links();

                // Mixyard (#193): PipeWire has listed the graph as it was at connection.
                if store_ref.initial_sync_done(seq.raw()) {
                    return;
                }

                // Pending Links
                if let Some(parent) = store_ref.get_pending_link_parent_id_by_seq(seq.raw())
                    && let Some(link_id) = store_ref.get_next_pending_link(seq.raw())
                {
                    debug!("Attempting to Create next Link: {}", parent);
                    let _ = create_port_link(&done_core, parent, link_id, done_link_store.clone());
                    return;
                }

                // --- Device sync ---
                if let Some((node_id, serial)) = store_ref.pending_device_syncs.remove(&seq.raw()) {
                    drop(store_ref);

                    // While in theory hitting this point, we SHOULD be completely ready and settled.
                    // In practice if we start linking up too quickly, we can experience some badness
                    // on the link. So provide a moment to settle.
                    if let Some(mainloop) = done_mainloop.upgrade() {
                        let timer_store = Rc::downgrade(&store_rc);
                        let timer = mainloop.loop_().add_timer(move |_| {
                            if let Some(store) = timer_store.upgrade() {
                                let mut store = store.borrow_mut();

                                // Mixyard: only for the device this delay was started for; the
                                // id may belong to another one by now, with its own delay.
                                if let Some(node) = store.unmanaged_device_nodes.get_mut(&node_id)
                                    && node.object_serial == serial
                                {
                                    node.is_synced = true;
                                    store.unmanaged_node_port_check(node_id);
                                }
                            }
                        });

                        timer.update_timer(Some(Duration::from_secs(1)), None);
                        std::mem::forget(timer);
                    }
                }
            })
            .register();

        this.borrow_mut()._core_listener = Some(core_listener);
    }

    pub fn create_node(&mut self, properties: NodeProperties) -> Result<()> {
        let listener_store = Rc::downgrade(&self.store);
        self.store
            .borrow_mut()
            .create_node(&self.core, properties, listener_store)
    }

    /// Mixyard (#193): a sync after the registry is bound. Its `done` follows every global
    /// that existed when the engine connected, so the store knows which devices to wait for.
    fn start_initial_sync(this: &Rc<RefCell<Self>>) {
        let this_ref = this.borrow();
        match this_ref.core.sync(0) {
            Ok(seq) => this_ref.store.borrow_mut().set_initial_sync(seq.raw()),
            Err(e) => {
                // Without the sync the listing's end is unknown: wait for nothing.
                warn!("Unable to sync with PipeWire after connecting: {}", e);
                this_ref.store.borrow_mut().initial_listing_complete();
            }
        }
    }

    /// Mixyard: applies the foreign-link rules (`crate::foreign`) on a timer for as long as
    /// the main loop runs. The timer holds the manager weakly: a strong reference to its
    /// registry would keep the PipeWire connection, and with it every Mixyard node, alive after
    /// the engine stops.
    fn start_foreign_link_timer(this: &Rc<RefCell<Self>>) {
        let manager = Rc::downgrade(this);
        let mainloop = this.borrow().mainloop.clone();
        let timer = mainloop.loop_().add_timer(move |_| {
            if let Some(manager) = manager.upgrade()
                && let Ok(manager) = manager.try_borrow()
                && let Ok(mut store) = manager.store.try_borrow_mut()
            {
                store.foreign_links_police(manager.registry.raw());
            }
        });
        timer.update_timer(Some(FOREIGN_LINK_TICK), Some(FOREIGN_LINK_TICK));
        // Lives as long as the main loop.
        std::mem::forget(timer);
    }

    pub fn create_matrix(&mut self, props: MatrixProperties) -> Result<()> {
        let listener_store = Rc::downgrade(&self.store);
        self.store
            .borrow_mut()
            .create_matrix(props, &self.core, listener_store)?;

        if !self.matrix_timer_started {
            let timer_store = Rc::downgrade(&self.store);
            let timer = self.mainloop.loop_().add_timer(move |_| {
                if let Some(store) = timer_store.upgrade()
                    && let Ok(mut store) = store.try_borrow_mut()
                {
                    store.matrix_tick();
                }
            });
            timer.update_timer(Some(MATRIX_TICK), Some(MATRIX_TICK));
            // Lives as long as the main loop, like the matrix itself.
            std::mem::forget(timer);
            self.matrix_timer_started = true;
        }
        Ok(())
    }

    pub fn matrix_sync(
        &mut self,
        id: Ulid,
        request: MatrixSyncRequest,
        done: Sender<()>,
    ) -> Result<()> {
        self.store.borrow_mut().matrix_sync(id, request, done)
    }

    pub fn matrix_apply(&mut self, id: Ulid, spec: MatrixSpec) -> Result<()> {
        self.store.borrow_mut().matrix_apply(id, spec)
    }

    pub fn remove_node(&mut self, id: Ulid) -> Result<()> {
        self.store.borrow_mut().managed_node_remove(id);
        Ok(())
    }

    pub fn create_filter(&mut self, props: FilterProperties) -> Result<()> {
        let listener_store = Rc::downgrade(&self.store);
        self.store
            .borrow_mut()
            .create_filter(&self.core, props, listener_store)
    }

    pub fn remove_filter(&mut self, id: Ulid) -> Result<()> {
        self.store.borrow_mut().managed_filter_remove(id);
        Ok(())
    }

    pub fn get_filter_values(&mut self, id: Ulid) -> Result<Vec<FilterProperty>> {
        self.store.borrow().managed_filter_get_parameters(id)
    }

    pub fn set_filter_value(&mut self, id: Ulid, key: u32, value: FilterValue) -> Result<String> {
        // We need to grab the filter from the store, and pass the value set..
        self.store
            .borrow_mut()
            .managed_filter_set_parameter(id, key, value)
    }

    pub fn set_filter_values(&mut self, id: Ulid, values: Vec<(u32, FilterValue)>) -> Result<()> {
        // We need to grab the filter from the store, and pass the value set..
        self.store
            .borrow_mut()
            .managed_filter_set_parameters(id, values)
    }

    pub fn create_link(
        &mut self,
        source: LinkType,
        dest: LinkType,
        serials: Vec<(u32, u32)>,
        sender: Sender<bool>,
    ) -> Result<()> {
        let listener_store = Rc::downgrade(&self.store);
        let mut store = self.store.borrow_mut();
        // Mixyard: the caller checked consent or arming for the device it knew by this id; if
        // the id now names another node, refuse rather than link that one.
        if let Some((id, serial)) = store.unexpected_serial(&serials) {
            warn!("Not linking node {id}: it no longer has serial {serial}");
            let _ = sender.send(false);
            return Ok(());
        }
        if store.link_is_cut(&source, &dest) {
            warn!("Not linking {source:?} to {dest:?}: the device is being revoked or disarmed");
            let _ = sender.send(false);
            return Ok(());
        }
        let parent_id = store.create_link(&self.core, source, dest, sender, listener_store)?;
        store.pending_link_expect_serials(parent_id, serials);
        Ok(())
    }

    pub fn remove_link(&mut self, source: LinkType, destination: LinkType) -> Result<()> {
        self.store
            .borrow_mut()
            .managed_link_remove(&source, &destination);
        Ok(())
    }

    pub fn remove_all_unmanaged_links(&mut self, node: u32) -> Result<()> {
        for (&id, link) in self.store.borrow().get_unmanaged_links() {
            if link.input_node == node || link.output_node == node {
                self.registry.destroy_global(id);
            }
        }

        Ok(())
    }

    fn set_application_target(&mut self, app_id: u32, target: Ulid) -> Result<()> {
        // Mixyard: never write stream targets into the `default` metadata (see the daemon's
        // ALLOW_APPLICATION_ROUTING). This also stops re-sends for remembered assignments.
        if !ALLOW_STREAM_TARGET_WRITES {
            bail!("Writing application targets is disabled in this Mixyard version");
        }
        let (pw_id, object_serial) = {
            let store = self.store.borrow();
            if let Some(target) = store.managed_node_get(target) {
                (target.pw_id, target.object_serial)
            } else {
                bail!("Target Not Found");
            }
        };

        let mut store = self.store.borrow_mut();
        if let Some(pw_id) = pw_id {
            store.unmanaged_node_set_meta(
                app_id,
                String::from("target.node"),
                Some(String::from("Spa:Id")),
                Some(pw_id.to_string()),
            );
        }
        if let Some(serial) = object_serial {
            store.unmanaged_node_set_meta(
                app_id,
                String::from("target.object"),
                Some(String::from("Spa:Id")),
                Some(serial.to_string()),
            );
        }

        Ok(())
    }

    fn clear_application_target(&mut self, app_id: u32) -> Result<()> {
        if !ALLOW_STREAM_TARGET_WRITES {
            bail!("Writing application targets is disabled in this Mixyard version");
        }
        let mut store = self.store.borrow_mut();

        // This should (in theory) route a target to the default
        store.unmanaged_node_set_meta(
            app_id,
            String::from("target.node"),
            Some(String::from("Spa:Id")),
            Some("-1".to_string()),
        );
        store.unmanaged_node_set_meta(
            app_id,
            String::from("target.object"),
            Some(String::from("Spa:Id")),
            Some("-1".to_string()),
        );
        Ok(())
    }

    fn set_node_volume(&mut self, id: Ulid, volume: u8) -> Result<()> {
        self.store.borrow_mut().set_volume(id, volume)
    }

    fn set_application_volume(&mut self, id: u32, volume: u8) -> Result<()> {
        self.store.borrow_mut().set_application_volume(id, volume)
    }

    fn set_application_muted(&mut self, id: u32, state: bool) -> Result<()> {
        self.store.borrow_mut().set_application_muted(id, state)
    }

    fn set_device_volume(&mut self, id: u32, volume: u8) -> Result<()> {
        self.store
            .borrow_mut()
            .unmanaged_node_set_volume(id, volume)
    }
    fn set_device_muted(&mut self, id: u32, muted: bool) -> Result<()> {
        self.store.borrow_mut().unmanaged_node_set_mute(id, muted)
    }
    fn mute_device_if_unmuted(&mut self, id: u32) -> Result<Option<DeviceRoute>> {
        self.store.borrow_mut().unmanaged_node_mute_if_unmuted(id)
    }
    fn release_device_mute(&mut self, id: u32, route: DeviceRoute) -> Result<()> {
        self.store
            .borrow_mut()
            .unmanaged_node_release_mute(id, route)
    }

    fn set_default_device(&mut self, class: MediaClass, node: NodeTarget) -> Result<()> {
        if !ALLOW_DEFAULT_DEVICE_WRITES {
            bail!("Changing the default device is disabled in this Mixyard version");
        }
        match class {
            MediaClass::Source => self.store.borrow_mut().set_default_source_node(node)?,
            MediaClass::Sink => self.store.borrow_mut().set_default_sink_node(node)?,
            MediaClass::Duplex => bail!("Can't set defaults on Duplex!"),
        }
        Ok(())
    }

    fn set_node_mute(&mut self, id: Ulid, mute: bool) -> Result<()> {
        self.store.borrow_mut().set_mute(id, mute)
    }
}

impl Drop for PipewireManager {
    fn drop(&mut self) {
        debug!("Dropping Pipewire Manager, cleaning up resources");
    }
}

pub fn run_pw_main_loop(
    pw_rx: PWReceiver,
    start_tx: oneshot::Sender<Result<()>>,
    callback_tx: mpsc::Sender<PipewireReceiver>,
) -> PipewireStop {
    debug!("Initialising Pipewire..");
    #[cfg(feature = "fault-injection")]
    if let Ok(spec) = std::env::var(crate::store::fault::LINK_LANDS_ON) {
        warn!(
            "Fault injection enabled: {}={spec}",
            crate::store::fault::LINK_LANDS_ON
        );
    }

    let Ok(mainloop) = MainLoopRc::new(None) else {
        start_tx
            .send(Err(anyhow!("Unable to create MainLoop")))
            .expect("OneShot Channel is broken!");
        return PipewireStop::Unclean;
    };
    // Mixyard: the context runs every filter's process callback, the mix matrix included, on its
    // data thread. PipeWire 1.0 to 1.2 give that thread real-time priority only with this client
    // configuration, and leave it at normal priority with the default one, where any busy program
    // makes the audio drop out. Newer versions treat it as another name for the default.
    let realtime = properties!("config.name" => "client-rt.conf");
    let Ok(context) = context::ContextRc::new(&mainloop, Some(realtime)) else {
        start_tx
            .send(Err(anyhow!("Unable to create Context")))
            .expect("OneShot Channel is broken!");
        return PipewireStop::Unclean;
    };

    // Now we create a core, and flag it as a manager
    let Ok(core) = context.connect_rc(Some(properties!(
        *MEDIA_CATEGORY => "Manager",
    ))) else {
        start_tx
            .send(Err(anyhow!("Unable to Fetch Core from Context")))
            .expect("OneShot Channel is broken!");
        return PipewireStop::Unclean;
    };

    let mainloop_error = mainloop.clone();
    let _core_listener = core
        .add_listener_local()
        .info(|info| {
            info!(
                "[PipeWire] Core Info: Name: {}, Version: {}, User Name: {}, Host Name: {}",
                info.name(),
                info.version(),
                info.user_name(),
                info.host_name()
            );
        })
        .error(move |id, _seq, res, msg| {
            if id == 0 {
                if res == -2 {
                    // -ENOENT: stale proxy race condition, safe to ignore
                    debug!("[PipeWire] Stale proxy: {}", msg);
                } else {
                    error!(
                        "[PipeWire] Core error (res={}): {}, shutting down",
                        res, msg
                    );
                    mainloop_error.quit();
                }
            }
        })
        .register();

    let Ok(registry) = core.get_registry_rc() else {
        start_tx
            .send(Err(anyhow!("Unable to Fetch Registry from Core")))
            .expect("OneShot Channel is broken!");
        return PipewireStop::Unclean;
    };

    let manager = Rc::new(RefCell::new(PipewireManager::new(
        core,
        mainloop.clone(),
        registry,
        callback_tx.clone(),
    )));
    PipewireManager::create_core_listener(&manager);
    PipewireManager::start_initial_sync(&manager);
    PipewireManager::start_foreign_link_timer(&manager);
    let teardown_store = manager.borrow().store.clone();

    let receiver_clone = mainloop.clone();
    let _receiver = pw_rx.attach(mainloop.loop_(), {
        move |message| match message {
            PipewireInternalMessage::Quit(_, result) => {
                debug!("[PipeWire] Triggering Main Loop Quit");
                let _ = result.send(Ok(()));
                receiver_clone.quit();
            }
            // For the message loop only.
            PipewireInternalMessage::Ended => {}
            PipewireInternalMessage::CutDevice(cut, node, side) => {
                (manager.borrow().store.borrow_mut()).device_cut(cut, node, side);
            }
            PipewireInternalMessage::EndDeviceCut(cut) => {
                (manager.borrow().store.borrow_mut()).device_cut_end(cut);
            }
            PipewireInternalMessage::CreateDeviceNode(props, result) => {
                let _ = result.send(manager.borrow_mut().create_node(props));
            }
            PipewireInternalMessage::CreateFilterNode(props, result) => {
                let _ = result.send(manager.borrow_mut().create_filter(props));
            }
            PipewireInternalMessage::CreateDeviceLink(
                source,
                destination,
                serials,
                sender,
                result,
            ) => {
                let _ = result.send(manager.borrow_mut().create_link(
                    source,
                    destination,
                    serials,
                    sender,
                ));
            }

            PipewireInternalMessage::CreateMatrix(props, result) => {
                let _ = result.send(manager.borrow_mut().create_matrix(props));
            }
            PipewireInternalMessage::MatrixSync(id, request, done, result) => {
                let _ = result.send(manager.borrow_mut().matrix_sync(id, request, done));
            }
            PipewireInternalMessage::MatrixApply(id, spec, result) => {
                let _ = result.send(manager.borrow_mut().matrix_apply(id, spec));
            }

            PipewireInternalMessage::RemoveDeviceNode(id, result) => {
                let _ = result.send(manager.borrow_mut().remove_node(id));
            }

            PipewireInternalMessage::RemoveDeviceLink(source, destination, result) => {
                let _ = result.send(manager.borrow_mut().remove_link(source, destination));
            }
            PipewireInternalMessage::RemoveFilterNode(ulid, result) => {
                let _ = result.send(manager.borrow_mut().remove_filter(ulid));
            }

            PipewireInternalMessage::DestroyUnmanagedLinks(id, result) => {
                let _ = result.send(manager.borrow_mut().remove_all_unmanaged_links(id));
            }

            PipewireInternalMessage::GetFilterParameters(id, result) => {
                let _ = result.send(manager.borrow_mut().get_filter_values(id));
            }

            PipewireInternalMessage::SetFilterValue(id, key, value, result) => {
                let _ = result.send(manager.borrow_mut().set_filter_value(id, key, value));
            }
            PipewireInternalMessage::SetFilterValues(id, values, result) => {
                let _ = result.send(manager.borrow_mut().set_filter_values(id, values));
            }
            PipewireInternalMessage::SetNodeVolume(id, volume, result) => {
                let _ = result.send(manager.borrow_mut().set_node_volume(id, volume));
            }

            PipewireInternalMessage::SetNodeMute(id, mute, result) => {
                let _ = result.send(manager.borrow_mut().set_node_mute(id, mute));
            }

            PipewireInternalMessage::SetApplicationTarget(id, target, result) => {
                let _ = result.send(manager.borrow_mut().set_application_target(id, target));
            }

            PipewireInternalMessage::SetApplicationVolume(id, volue, result) => {
                let _ = result.send(manager.borrow_mut().set_application_volume(id, volue));
            }
            PipewireInternalMessage::SetApplicationMute(id, state, result) => {
                let _ = result.send(manager.borrow_mut().set_application_muted(id, state));
            }

            PipewireInternalMessage::SetDeviceVolume(id, volume, result) => {
                let _ = result.send(manager.borrow_mut().set_device_volume(id, volume));
            }
            PipewireInternalMessage::SetDeviceMute(id, muted, result) => {
                let _ = result.send(manager.borrow_mut().set_device_muted(id, muted));
            }
            PipewireInternalMessage::EndInitialDevices(result) => {
                (manager.borrow().store.borrow_mut()).initial_devices_end();
                let _ = result.send(Ok(()));
            }
            PipewireInternalMessage::MuteDeviceIfUnmuted(id, sent) => {
                let _ = sent.send(manager.borrow_mut().mute_device_if_unmuted(id));
            }
            PipewireInternalMessage::ReleaseDeviceMute(id, route, result) => {
                let _ = result.send(manager.borrow_mut().release_device_mute(id, route));
            }

            PipewireInternalMessage::SetDefaultDevice(class, node, result) => {
                let _ = result.send(manager.borrow_mut().set_default_device(class, node));
            }

            PipewireInternalMessage::ClearApplicationTarget(id, result) => {
                let _ = result.send(manager.borrow_mut().clear_application_target(id));
            }
        }
    });

    debug!("Pipewire Initialised, starting mainloop");
    start_tx.send(Ok(())).expect("OneShot Channel is broken!");
    mainloop.run();

    // Mixyard: tear the filters and the matrix down here, where the result
    // can be reported.
    let filters_closed = teardown_store.borrow_mut().filters_close();
    let matrix_closed = teardown_store.borrow_mut().matrix_close();
    let stop = if filters_closed && matrix_closed {
        PipewireStop::Clean
    } else {
        warn!("[PIPEWIRE] A filter did not disconnect cleanly");
        PipewireStop::Leaked
    };

    let _ = callback_tx.send(PipewireReceiver::Exited);

    info!("[PIPEWIRE] Main Loop Terminated");
    stop
}

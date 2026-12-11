//! Binding of configured real devices to the user's PipeWire session (W4).
//!
//! `resolve` is the pure core: it reads one `pw-dump` snapshot and maps each
//! wanted `deviceUid` to the node's current `object.serial` and `node.name`.
//! `start_resolve` is a thin non-blocking wrapper that captures that snapshot
//! with the same bounded `pw-dump` child the inventory uses.
//!
//! Rules (docs/linux-preview.md, "Binding (W4)"):
//! - `deviceUid` is `pipewire:node.name:<exact node.name>`, as the inventory
//!   reports it. Any other form names no PipeWire node and is `Missing`.
//! - Mixyard-owned nodes (a `mixyard.` name or a `mixyard.owner` property,
//!   the discovery rule) are removed before matching, so Mixyard never binds
//!   its own nodes and a look-alike name cannot cause feedback.
//! - `Capture` matches only `Audio/Source`, `Playback` only `Audio/Sink`. A node
//!   with the right name but another class does not count (`Missing`).
//! - Two or more eligible nodes with one name are `Ambiguous`; nothing binds.
//! - `object.serial` may be a JSON number or a decimal string (pw-dump differs
//!   across releases). An eligible, unambiguous node whose serial is anything
//!   else fails the whole resolve: the dump format is not what we understand.
//! - A `bluez5.loopback` placeholder or a node in error state is never
//!   eligible: linking a placeholder can switch a headset profile
//!   (adapters/linux/README.md). A want that only matches one is `Missing`.
//! - Only eligible device nodes matter. App streams with any role,
//!   `bluez5.loopback` nodes, nodes in error state, nodes without a media
//!   class or with an unusable name are ignored, never an error, even though
//!   full-graph inventory discovery refuses some of them.
use super::super::discovery::{
    self, identity, is, ordinary_media_role, owned, MAX_DUMP, MAX_OBJECTS,
};
use super::super::inventory::{Options, MAX_ENTRIES, MAX_ID_BYTES};
use super::super::inventory_json::Unique;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub type Result<T> = std::result::Result<T, &'static str>;

/// Prefix of a Linux `deviceUid`; the rest is the exact `node.name`.
pub const DEVICE_UID_PREFIX: &str = "pipewire:node.name:";
/// At most one want per configured source and output.
pub const MAX_WANTS: usize = 2 * MAX_ENTRIES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A `mic` source: the real `Audio/Source` Mixyard captures from.
    Capture,
    /// A `device` output: the real `Audio/Sink` Mixyard plays into.
    Playback,
}
impl Kind {
    fn media_class(self) -> &'static str {
        match self {
            Kind::Capture => "Audio/Source",
            Kind::Playback => "Audio/Sink",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    /// Exactly one eligible node. The worker links only if the node with this
    /// serial still has this name and class.
    Ready { node_serial: u64, node_name: String },
    /// No eligible node with that name (absent, wrong class, Mixyard-owned,
    /// a `bluez5.loopback` placeholder or in error state).
    Missing,
    /// Several eligible nodes share the name; binding refuses to guess.
    Ambiguous,
}

/// One bounded resolve. Polling never waits for subprocess I/O; dropping it
/// kills and reaps the `pw-dump` child.
pub trait Resolve {
    /// `Ok(None)` while pending, then `Ok(Some(results))` in `wants` order.
    /// `Err` means the resolve failed as a whole (capture failed, snapshot
    /// over its bounds, or a wanted node's serial unusable; see [`resolve`]).
    /// Treat it as "binding unknown", never as every endpoint missing.
    fn poll(&mut self) -> Result<Option<Vec<Bound>>>;
}

/// Starts a fresh snapshot of the session for `wants` (kind, deviceUid).
pub fn start_resolve(wants: Vec<(Kind, String)>) -> Result<Box<dyn Resolve>> {
    start_resolve_with(&Options::default(), wants)
}

/// As `start_resolve`, with an owned fixture executable in place of
/// `/usr/bin/pw-dump` (trusted local launch configuration, tests only).
pub fn start_resolve_with(
    options: &Options,
    wants: Vec<(Kind, String)>,
) -> Result<Box<dyn Resolve>> {
    check_wants(&wants)?;
    Ok(Box::new(Job {
        dump: discovery::Job::start(options)?,
        wants,
    }))
}

struct Job {
    dump: discovery::Job,
    wants: Vec<(Kind, String)>,
}
impl Resolve for Job {
    fn poll(&mut self) -> Result<Option<Vec<Bound>>> {
        match self.dump.poll_dump()? {
            Some(dump) => resolve(dump, &self.wants).map(Some),
            None => Ok(None),
        }
    }
}

fn check_wants(wants: &[(Kind, String)]) -> Result<()> {
    if wants.len() > MAX_WANTS {
        return Err("session-binding-exceeds-2048-wants");
    }
    if wants.iter().any(|(_, uid)| uid.len() > MAX_ID_BYTES) {
        return Err("session-binding-device-uid-exceeds-4096-bytes");
    }
    Ok(())
}

/// One node as binding sees it. Unknown pw-dump fields are ignored.
struct Node<'a> {
    name: String,
    class: Option<&'a str>,
    serial: Option<u64>,
    owned: bool,
    /// `bluez5.loopback` placeholder or error state: never linked.
    unlinkable: bool,
    props: &'a Map<String, Value>,
}

/// The named nodes of one `pw-dump` array. Bounded: at most 8192 objects
/// (the caller enforces 4 MiB and unique keys). Oversized input is rejected,
/// never truncated; malformed individual objects are skipped.
fn nodes(dump: &Value) -> Result<Vec<Node<'_>>> {
    let objects = dump.as_array().ok_or("session-snapshot-expected-array")?;
    if objects.len() > MAX_OBJECTS {
        return Err("session-snapshot-exceeds-8192-objects");
    }
    let mut nodes = Vec::new();
    for object in objects {
        // Anything that cannot be a named node is skipped, never fatal:
        // problems on unrelated objects must not fail a binding.
        if !is(object, "Node") {
            continue;
        }
        let Some(props) = object["info"]["props"].as_object() else {
            continue;
        };
        // Same name rules as inventory (string, or integer as decimal; at
        // most 4096 bytes; no control characters). A name inventory could
        // not report can never equal a deviceUid, so the node is skipped.
        let Some(Ok(name)) = props.get("node.name").map(identity) else {
            continue;
        };
        // Any loopback value but false counts as a placeholder (fail safe).
        let placeholder = props
            .get("bluez5.loopback")
            .is_some_and(|v| *v != Value::Bool(false) && *v != "false");
        nodes.push(Node {
            owned: owned(props),
            unlinkable: placeholder || object["info"]["state"] == "error",
            class: props.get("media.class").and_then(Value::as_str),
            serial: props.get("object.serial").and_then(serial),
            name,
            props,
        });
    }
    Ok(nodes)
}

fn serial(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s)
            if (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) =>
        {
            s.parse().ok()
        }
        _ => None,
    }
}

fn parse(dump: &[u8]) -> Result<Value> {
    if dump.len() > MAX_DUMP {
        return Err("session-snapshot-exceeds-4MiB");
    }
    let Unique(value) = serde_json::from_slice(dump)
        .map_err(|_| "session-snapshot-malformed-json-or-duplicate-key")?;
    Ok(value)
}

/// Pure binding: one snapshot, results in `wants` order.
///
/// `Err` fails the whole resolve, not one endpoint: the snapshot is not JSON,
/// exceeds its bounds, or the single eligible node for some want has a
/// missing or non-integer `object.serial`. `Bound` has no per-endpoint error,
/// and a real pw-dump always emits a serial, so 0.1 accepts that one broken
/// wanted node blocks the others. Callers report a failed resolve, never
/// "all missing".
pub fn resolve(dump: &[u8], wants: &[(Kind, String)]) -> Result<Vec<Bound>> {
    check_wants(wants)?;
    let dump = parse(dump)?;
    let nodes = nodes(&dump)?;
    wants
        .iter()
        .map(|(kind, uid)| {
            let Some(name) = uid.strip_prefix(DEVICE_UID_PREFIX) else {
                return Ok(Bound::Missing);
            };
            let mut eligible = nodes.iter().filter(|n| {
                !n.owned && !n.unlinkable && n.name == name && n.class == Some(kind.media_class())
            });
            match (eligible.next(), eligible.next()) {
                (None, _) => Ok(Bound::Missing),
                (Some(_), Some(_)) => Ok(Bound::Ambiguous),
                (Some(node), None) => Ok(Bound::Ready {
                    node_serial: node
                        .serial
                        .ok_or("session-snapshot-invalid-object-serial")?,
                    node_name: node.name.clone(),
                }),
            }
        })
        .collect()
}

/// WirePlumber `target.object` moves for app streams (optional W4 helper).
///
/// `apps` pairs an `app` selector's `applicationId` with the `node.name` of
/// the Mixyard sink created for that source. Returns `(stream serial, sink
/// node.name)` for every playback stream (`Stream/Output/Audio`, not
/// Mixyard-owned) whose exact `application.id` matches, in snapshot order.
/// Only streams with an ordinary media role (the inventory allowlist) move:
/// a call (`Communication`, unknown or absent role) from the same app is
/// never pushed into a mix, since it needs a call-return group.
/// Matching uses `application.id` only, the identity the inventory reports;
/// `application.process.binary` is a different namespace and is not used.
/// A move is returned only when the target is a present `Audio/Sink` with
/// that unique name whose `mixyard.owner` is this runtime's `instance`, and an `applicationId` listed with
/// two different sinks moves nothing. Streams already targeting the sink by
/// name or serial are skipped. Nothing is executed here.
pub fn app_stream_moves(
    dump: &[u8],
    instance: &str,
    apps: &[(String, String)],
) -> Result<Vec<(u64, String)>> {
    if apps.len() > MAX_ENTRIES
        || apps
            .iter()
            .any(|(a, s)| a.len() > MAX_ID_BYTES || s.len() > MAX_ID_BYTES)
    {
        return Err("session-moves-input-exceeds-bounds");
    }
    let dump = parse(dump)?;
    let nodes = nodes(&dump)?;
    // applicationId -> target sink, or None when listed with conflicting sinks.
    let mut targets: BTreeMap<&str, Option<(&str, u64)>> = BTreeMap::new();
    for (app, sink) in apps {
        let mut sinks = nodes.iter().filter(|n| {
            n.props.get("mixyard.owner").and_then(Value::as_str) == Some(instance)
                && n.name == *sink
                && n.class == Some("Audio/Sink")
        });
        let target = match (sinks.next(), sinks.next()) {
            (Some(node), None) => node.serial.map(|serial| (sink.as_str(), serial)),
            _ => None,
        };
        let entry = targets.entry(app.as_str()).or_insert(target);
        if entry.map(|(name, _)| name) != Some(sink.as_str()) {
            *entry = None;
        }
    }
    let mut moves = Vec::new();
    for node in nodes.iter().filter(|n| {
        !n.owned && n.class == Some("Stream/Output/Audio") && ordinary_media_role(n.props)
    }) {
        let (Some(serial), Some(app)) = (node.serial, node.props.get("application.id")) else {
            continue;
        };
        let Ok(app) = identity(app) else { continue };
        let Some(Some((sink, sink_serial))) = targets.get(app.as_str()) else {
            continue;
        };
        let current = node.props.get("target.object");
        if current.is_some_and(|t| t == *sink || self::serial(t) == Some(*sink_serial)) {
            continue;
        }
        moves.push((serial, sink.to_string()));
    }
    Ok(moves)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MIC: &str = "alsa_input.pci-0000_00_1f.3.analog-stereo";
    const SPEAKERS: &str = "alsa_output.pci-0000_00_1f.3.analog-stereo";

    fn uid(name: &str) -> String {
        format!("{DEVICE_UID_PREFIX}{name}")
    }
    fn bytes(v: &Value) -> Vec<u8> {
        serde_json::to_vec(v).unwrap()
    }
    fn node(id: u64, serial: Value, name: &str, class: &str) -> Value {
        json!({"id":id,"type":"PipeWire:Interface:Node","version":3,"permissions":["r","x"],
            "info":{"state":"suspended","error":null,"props":{
                "object.serial":serial,"node.name":name,"media.class":class,"node.description":name}}})
    }
    /// Real-shaped session: a PipeWire 1.0.5-style source with a numeric
    /// serial and a 1.4-style sink with a string serial, plus the extra
    /// fields pw-dump emits (ignored).
    fn session() -> Value {
        json!([
            {"id":0,"type":"PipeWire:Interface:Core","version":4,"permissions":["r","w","x","m"],
             "info":{"cookie":1234,"user-name":"u","host-name":"h","version":"1.0.5","name":"pipewire-0",
                     "change-mask":["props"],"props":{"config.name":"pipewire.conf","object.serial":0}}},
            {"id":47,"type":"PipeWire:Interface:Device","info":{"props":{"device.name":"alsa_card.pci-0000_00_1f.3","object.serial":47}}},
            {"id":52,"type":"PipeWire:Interface:Node","version":3,"permissions":["r","w","x","m"],
             "info":{"max-input-ports":0,"max-output-ports":65,"change-mask":["input-ports","output-ports","state","props","params"],
                     "n-input-ports":0,"n-output-ports":2,"state":"suspended","error":null,
                     "props":{"alsa.card":0,"api.alsa.path":"front:0","client.id":33,"device.api":"alsa","device.id":47,
                              "factory.id":19,"factory.name":"api.alsa.pcm.source","media.class":"Audio/Source",
                              "node.description":"Built-in Audio Analog Stereo","node.name":MIC,"node.nick":"ALC257 Analog",
                              "object.id":52,"object.path":"alsa:pcm:0:front:0:capture","object.serial":52,"priority.session":2009},
                     "params":{"EnumFormat":[],"Format":[]}}},
            {"id":53,"type":"PipeWire:Interface:Node","version":3,"permissions":["r","w","x","m"],
             "info":{"max-input-ports":65,"max-output-ports":0,"state":"idle","error":null,
                     "props":{"api.alsa.path":"front:0","card.profile.device":4,"client.id":33,"device.api":"alsa","device.id":47,
                              "factory.name":"api.alsa.pcm.sink","media.class":"Audio/Sink","node.description":"Built-in Audio Analog Stereo",
                              "node.name":SPEAKERS,"object.id":53,"object.serial":"2911","port.group":"playback"}}},
            {"id":60,"type":"PipeWire:Interface:Link","info":{"output-node-id":52,"input-node-id":53,"props":{"object.serial":"3000"}}}
        ])
    }

    #[test]
    fn serials_bind_from_number_and_string_across_pipewire_versions() {
        let out = resolve(
            &bytes(&session()),
            &[(Kind::Capture, uid(MIC)), (Kind::Playback, uid(SPEAKERS))],
        )
        .unwrap();
        assert_eq!(
            out,
            vec![
                Bound::Ready {
                    node_serial: 52,
                    node_name: MIC.into()
                },
                Bound::Ready {
                    node_serial: 2911,
                    node_name: SPEAKERS.into()
                },
            ]
        );
    }

    #[test]
    fn results_follow_wants_order_and_repeat_wants() {
        let wants = [
            (Kind::Playback, uid(SPEAKERS)),
            (Kind::Capture, uid("gone")),
            (Kind::Playback, uid(SPEAKERS)),
        ];
        let out = resolve(&bytes(&session()), &wants).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[1], Bound::Missing);
        assert_eq!(out[0], out[2]);
        assert!(resolve(&bytes(&session()), &[]).unwrap().is_empty());
    }

    #[test]
    fn mixyard_owned_node_with_matching_name_is_never_bound() {
        let mut g = session();
        // Owned look-alike only: missing, not bound. Presence of the
        // mixyard.owner property is the marker, whatever its value.
        g[2]["info"]["props"]["mixyard.owner"] = json!("default");
        g[3]["info"]["props"]["mixyard.owner"] = json!(false);
        let wants = [(Kind::Capture, uid(MIC)), (Kind::Playback, uid(SPEAKERS))];
        assert_eq!(
            resolve(&bytes(&g), &wants).unwrap(),
            vec![Bound::Missing, Bound::Missing]
        );
        // An owned twin next to the real device is excluded before matching,
        // so it neither binds nor makes the real device ambiguous.
        let mut g = session();
        let mut twin = node(70, json!(7000), MIC, "Audio/Source");
        twin["info"]["props"]["mixyard.owner"] = json!("default");
        g.as_array_mut().unwrap().push(twin);
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]).unwrap(),
            vec![Bound::Ready {
                node_serial: 52,
                node_name: MIC.into()
            }]
        );
        // The mixyard. name prefix is owned without the property.
        let mut g = session();
        g.as_array_mut().unwrap().push(node(
            71,
            json!(71),
            "mixyard.default.mic.call",
            "Audio/Source",
        ));
        assert_eq!(
            resolve(
                &bytes(&g),
                &[(Kind::Capture, uid("mixyard.default.mic.call"))]
            )
            .unwrap(),
            vec![Bound::Missing]
        );
    }

    #[test]
    fn missing_when_no_node_has_the_name_or_the_uid_is_not_a_node_name() {
        let wants = [
            (Kind::Capture, uid("alsa_input.usb-headset")),
            (Kind::Capture, MIC.to_string()), // bare name: not the inventory's deviceUid form
            (Kind::Playback, format!("wasapi:{SPEAKERS}")),
            (Kind::Playback, uid("")),
        ];
        assert_eq!(
            resolve(&bytes(&session()), &wants).unwrap(),
            vec![Bound::Missing; 4]
        );
    }

    #[test]
    fn wrong_media_class_is_missing() {
        // Name exists, class differs: a sink is never captured, a source never played into.
        let wants = [(Kind::Playback, uid(MIC)), (Kind::Capture, uid(SPEAKERS))];
        assert_eq!(
            resolve(&bytes(&session()), &wants).unwrap(),
            vec![Bound::Missing, Bound::Missing]
        );
        let mut g = session();
        g[2]["info"]["props"]["media.class"] = json!("Audio/Source/Virtual");
        g[3]["info"]["props"]
            .as_object_mut()
            .unwrap()
            .remove("media.class");
        let wants = [(Kind::Capture, uid(MIC)), (Kind::Playback, uid(SPEAKERS))];
        assert_eq!(
            resolve(&bytes(&g), &wants).unwrap(),
            vec![Bound::Missing, Bound::Missing]
        );
    }

    #[test]
    fn two_eligible_nodes_with_one_name_are_ambiguous() {
        let mut g = session();
        g.as_array_mut()
            .unwrap()
            .push(node(80, json!(8000), MIC, "Audio/Source"));
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]).unwrap(),
            vec![Bound::Ambiguous]
        );
        // A same-named node of another class is not eligible, so not ambiguous.
        let mut g = session();
        g.as_array_mut()
            .unwrap()
            .push(node(81, json!(8100), MIC, "Audio/Sink"));
        assert_eq!(
            resolve(
                &bytes(&g),
                &[(Kind::Capture, uid(MIC)), (Kind::Playback, uid(MIC))]
            )
            .unwrap(),
            vec![
                Bound::Ready {
                    node_serial: 52,
                    node_name: MIC.into()
                },
                Bound::Ready {
                    node_serial: 8100,
                    node_name: MIC.into()
                },
            ]
        );
    }

    #[test]
    fn non_integer_serial_on_the_bound_node_fails_closed() {
        for bad in [
            json!(52.5),
            json!(-1),
            json!("52a"),
            json!(""),
            json!(" 52"),
            json!("99999999999999999999"),
            json!(null),
            json!([52]),
        ] {
            let mut g = session();
            g[2]["info"]["props"]["object.serial"] = bad.clone();
            assert_eq!(
                resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]),
                Err("session-snapshot-invalid-object-serial"),
                "{bad}"
            );
            // Other endpoints are unaffected when nobody wants that node.
            assert!(matches!(
                resolve(&bytes(&g), &[(Kind::Playback, uid(SPEAKERS))]).unwrap()[0],
                Bound::Ready { .. }
            ));
        }
        let mut g = session();
        g[2]["info"]["props"]
            .as_object_mut()
            .unwrap()
            .remove("object.serial");
        assert!(resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]).is_err());
        g[2]["info"]["props"]["object.serial"] = json!(u64::MAX);
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]).unwrap(),
            vec![Bound::Ready {
                node_serial: u64::MAX,
                node_name: MIC.into()
            }]
        );
    }

    #[test]
    fn bounded_input_is_rejected_never_truncated() {
        let want = [(Kind::Capture, uid(MIC))];
        assert_eq!(
            resolve(&vec![b' '; MAX_DUMP + 1], &want),
            Err("session-snapshot-exceeds-4MiB")
        );
        let many = Value::Array(vec![
            json!({"id":1,"type":"PipeWire:Interface:Port"});
            MAX_OBJECTS + 1
        ]);
        assert_eq!(
            resolve(&bytes(&many), &want),
            Err("session-snapshot-exceeds-8192-objects")
        );
        assert!(resolve(b"{\"a\":1}", &want).is_err());
        assert!(resolve(b"[{\"id\":1,\"id\":2}]", &want).is_err());
        assert!(resolve(b"[", &want).is_err());
        let wants = vec![(Kind::Capture, uid(MIC)); MAX_WANTS + 1];
        assert_eq!(
            resolve(&bytes(&session()), &wants),
            Err("session-binding-exceeds-2048-wants")
        );
        let wants = [(Kind::Capture, uid(&"n".repeat(MAX_ID_BYTES)))];
        assert!(resolve(&bytes(&session()), &wants).is_err());
    }

    #[test]
    fn unknown_fields_and_unrelated_objects_are_ignored() {
        let mut g = session();
        g[2]["info"]["props"]["some.future.key"] = json!({"nested":[1,2]});
        g[2]["unexpected"] = json!(true);
        let arr = g.as_array_mut().unwrap();
        arr.push(json!({"id":90,"type":"PipeWire:Interface:Node","info":null}));
        arr.push(json!({"id":91,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Audio/Sink"}}}));
        arr.push(json!({"id":92,"type":"PipeWire:Interface:Metadata","props":{},"metadata":[]}));
        arr.push(json!({"id":93}));
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]).unwrap(),
            vec![Bound::Ready {
                node_serial: 52,
                node_name: MIC.into()
            }]
        );
    }

    #[test]
    fn problems_on_unrelated_nodes_never_fail_binding() {
        // Each of these makes full-graph inventory discovery refuse the
        // snapshot, or is not a device; binding ignores them all.
        let mut g = session();
        let long = "n".repeat(MAX_ID_BYTES + 1);
        g.as_array_mut().unwrap().extend([
            json!({"id":200,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":"Discord","media.class":"Stream/Output/Audio","media.role":"Communication",
                "object.serial":200}}}),
            json!({"id":201,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":"bluez_output.loop","media.class":"Audio/Sink","bluez5.loopback":true,
                "object.serial":"x"}}}),
            json!({"id":202,"type":"PipeWire:Interface:Node","info":{"state":"error","error":"boom","props":{
                "node.name":"broken","media.class":"Audio/Source","object.serial":"nope"}}}),
            json!({"id":203,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":"mixyard.default.filter","mixyard.owner":"default","node.autoconnect":false}}}),
            json!({"id":204,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":"someone.filter","object.serial":1.5}}}),
            json!({"id":205,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":long,"media.class":"Audio/Source"}}}),
            json!({"id":206,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":"bad\nname","media.class":"Audio/Source"}}}),
            json!({"id":207,"type":"PipeWire:Interface:Node","info":{"props":{
                "node.name":3.5,"media.class":"Audio/Sink"}}}),
            json!({"id":208,"type":"PipeWire:Interface:Node","info":{"props":"oops"}}),
            json!({"id":210,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{
                "node.name":"badserial","media.class":"Audio/Source","object.serial":"nope"}}}),
            json!({"id":209,"type":"PipeWire:Interface:Port","info":{"props":{"node.id":999}}}),
            json!(1),
            json!(null),
        ]);
        let wants = [
            (Kind::Capture, uid(MIC)),
            (Kind::Playback, uid(SPEAKERS)),
            (Kind::Capture, uid("badserial")), // its only eligible node has a bad serial
        ];
        assert_eq!(
            resolve(&bytes(&g), &wants[..2]).unwrap(),
            vec![
                Bound::Ready {
                    node_serial: 52,
                    node_name: MIC.into()
                },
                Bound::Ready {
                    node_serial: 2911,
                    node_name: SPEAKERS.into()
                },
            ]
        );
        // The failure is local to a want that hits a broken eligible node.
        assert_eq!(
            resolve(&bytes(&g), &wants),
            Err("session-snapshot-invalid-object-serial")
        );
        // Error-state and loopback nodes are not eligible, so their bad
        // serials cannot fail a resolve either.
        let wants = [
            (Kind::Capture, uid("broken")),
            (Kind::Playback, uid("bluez_output.loop")),
        ];
        assert_eq!(
            resolve(&bytes(&g), &wants).unwrap(),
            vec![Bound::Missing, Bound::Missing]
        );
        // Unusable names never match, not even an identical want.
        let wants = [
            (Kind::Capture, uid("bad\nname")),
            (Kind::Playback, uid("3.5")),
        ];
        assert_eq!(
            resolve(&bytes(&g), &wants).unwrap(),
            vec![Bound::Missing, Bound::Missing]
        );
    }

    #[test]
    fn loopback_placeholders_and_error_nodes_are_never_bound() {
        // Linking a bluez5.loopback placeholder can switch a headset profile
        // (adapters/linux/README.md); an error-state node cannot carry audio.
        for (key, value) in [
            ("bluez5.loopback", json!(true)),
            ("bluez5.loopback", json!("true")),
            ("bluez5.loopback", json!("unexpected")),
        ] {
            let mut g = session();
            g[3]["info"]["props"][key] = value.clone();
            assert_eq!(
                resolve(&bytes(&g), &[(Kind::Playback, uid(SPEAKERS))]).unwrap(),
                vec![Bound::Missing],
                "{value}"
            );
        }
        let mut g = session();
        g[2]["info"]["state"] = json!("error");
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Capture, uid(MIC))]).unwrap(),
            vec![Bound::Missing]
        );
        // Explicitly not a loopback still binds, and a placeholder next to
        // the real device neither binds nor makes it ambiguous.
        let mut g = session();
        g[3]["info"]["props"]["bluez5.loopback"] = json!(false);
        let mut placeholder = node(90, json!(9000), SPEAKERS, "Audio/Sink");
        placeholder["info"]["props"]["bluez5.loopback"] = json!(true);
        let mut failed = node(91, json!(9100), SPEAKERS, "Audio/Sink");
        failed["info"]["state"] = json!("error");
        g.as_array_mut().unwrap().extend([placeholder, failed]);
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Playback, uid(SPEAKERS))]).unwrap(),
            vec![Bound::Ready {
                node_serial: 2911,
                node_name: SPEAKERS.into()
            }]
        );
    }

    #[test]
    fn numeric_node_names_match_the_inventory_decimal_form() {
        let g = json!([node(5, json!(5), "unused", "Audio/Sink"),
            {"id":6,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":123,"media.class":"Audio/Sink","object.serial":6}}}]);
        assert_eq!(
            resolve(&bytes(&g), &[(Kind::Playback, uid("123"))]).unwrap(),
            vec![Bound::Ready {
                node_serial: 6,
                node_name: "123".into()
            }]
        );
    }

    fn stream(id: u64, serial: u64, app: &str) -> Value {
        json!({"id":id,"type":"PipeWire:Interface:Node","info":{"props":{
            "node.name":format!("{app}-stream"),"media.class":"Stream/Output/Audio",
            "application.id":app,"application.process.binary":"bin","media.role":"Music",
            "object.serial":serial}}})
    }

    #[test]
    fn app_streams_move_only_into_present_owned_mixyard_sinks() {
        let sink = "mixyard.default.sink.music";
        let mut owned = node(100, json!(1000), sink, "Audio/Sink");
        owned["info"]["props"]["mixyard.owner"] = json!("default");
        let mut placed = stream(103, 1030, "org.example.Player");
        placed["info"]["props"]["target.object"] = json!(sink);
        let mut by_serial = stream(104, 1040, "org.example.Player");
        by_serial["info"]["props"]["target.object"] = json!("1000");
        let mut own_stream = stream(105, 1050, "org.example.Player");
        own_stream["info"]["props"]["mixyard.owner"] = json!("default");
        let g = json!([
            owned,
            stream(101, 1010, "org.example.Player"),
            stream(102, 1020, "org.other"),
            placed,
            by_serial,
            own_stream
        ]);
        let apps = vec![("org.example.Player".to_string(), sink.to_string())];
        assert_eq!(
            app_stream_moves(&bytes(&g), "default", &apps).unwrap(),
            vec![(1010, sink.to_string())]
        );
        // Binary names are not identity.
        let apps = vec![("bin".to_string(), sink.to_string())];
        assert!(app_stream_moves(&bytes(&g), "default", &apps)
            .unwrap()
            .is_empty());
        // Target absent, or a non-owned sink with that name: no move.
        let apps = vec![(
            "org.example.Player".to_string(),
            "mixyard.default.sink.other".to_string(),
        )];
        assert!(app_stream_moves(&bytes(&g), "default", &apps)
            .unwrap()
            .is_empty());
        let mut g2 = g.clone();
        g2[0]["info"]["props"]
            .as_object_mut()
            .unwrap()
            .remove("mixyard.owner");
        g2[0]["info"]["props"]["node.name"] = json!("fake.sink");
        let apps = vec![("org.example.Player".to_string(), "fake.sink".to_string())];
        assert!(app_stream_moves(&bytes(&g2), "default", &apps)
            .unwrap()
            .is_empty());
        // One applicationId listed with two sinks moves nothing.
        let mut other = node(110, json!(1100), "mixyard.default.sink.chat", "Audio/Sink");
        other["info"]["props"]["mixyard.owner"] = json!("default");
        let mut g3 = g.clone();
        g3.as_array_mut().unwrap().push(other);
        let apps = vec![
            ("org.example.Player".to_string(), sink.to_string()),
            (
                "org.example.Player".to_string(),
                "mixyard.default.sink.chat".to_string(),
            ),
        ];
        assert!(app_stream_moves(&bytes(&g3), "default", &apps)
            .unwrap()
            .is_empty());
        // Only this instance's sinks are targets: another instance's sink, or
        // a mixyard.-named sink without the owner property, moves nothing.
        let apps = vec![("org.example.Player".to_string(), sink.to_string())];
        assert!(app_stream_moves(&bytes(&g), "other", &apps)
            .unwrap()
            .is_empty());
        let mut g4 = g.clone();
        g4[0]["info"]["props"]
            .as_object_mut()
            .unwrap()
            .remove("mixyard.owner");
        assert!(app_stream_moves(&bytes(&g4), "default", &apps)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn start_resolve_reads_the_bounded_pw_dump_child_and_fails_closed() {
        // The process path shares discovery's pw-dump job: pending until the
        // helper exits cleanly, then results; failures and stalls are Err.
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            thread,
            time::{Duration, Instant},
        };
        let directory =
            std::env::temp_dir().join(format!("mixyard-session-resolve-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let (helper, dump) = (directory.join("pw-dump"), directory.join("dump.json"));
        fs::write(&dump, bytes(&session())).unwrap();
        let script = |body: &str| {
            fs::write(&helper, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        };
        let options = Options {
            fixture_helper: Some(helper.clone()),
        };
        let wants = vec![(Kind::Capture, uid(MIC)), (Kind::Playback, uid("gone"))];
        let run = || {
            // The helper was just written. Another test thread can fork while
            // the write fd is open, and until that child execs, exec of the
            // helper fails with ETXTBSY (reported as helper-unavailable).
            // Only that spawn error is retried; every case below must start.
            let mut attempts = 0;
            let mut job = loop {
                match start_resolve_with(&options, wants.clone()) {
                    Err("discovery-helper-unavailable") if attempts < 50 => {
                        attempts += 1;
                        thread::sleep(Duration::from_millis(10));
                    }
                    started => break started.unwrap(),
                }
            };
            loop {
                match job.poll() {
                    Ok(None) => thread::sleep(Duration::from_millis(5)),
                    result => return result,
                }
            }
        };
        script(&format!("cat '{}'", dump.display()));
        assert_eq!(
            run().unwrap().unwrap(),
            vec![
                Bound::Ready {
                    node_serial: 52,
                    node_name: MIC.into()
                },
                Bound::Missing
            ]
        );
        for body in [
            "exit 1",
            "echo warning >&2",
            "printf '['",
            "sleep 30 & wait",
        ] {
            script(body);
            let start = Instant::now();
            assert!(run().is_err(), "{body}");
            assert!(start.elapsed() < Duration::from_secs(2), "{body}");
        }
        assert!(
            start_resolve_with(&options, vec![(Kind::Capture, uid(MIC)); MAX_WANTS + 1]).is_err()
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn call_streams_are_never_moved_into_a_mix() {
        // A browser routed as an `app` source may also carry a call; the call
        // needs a call-return group, so only ordinary media roles move.
        let sink = "mixyard.default.sink.music";
        let mut owned = node(100, json!(1000), sink, "Audio/Sink");
        owned["info"]["props"]["mixyard.owner"] = json!("default");
        let app = "org.example.Browser";
        let mut call = stream(101, 1010, app);
        call["info"]["props"]["media.role"] = json!("Communication");
        let mut unknown = stream(102, 1020, app);
        unknown["info"]["props"]["media.role"] = json!("Phone");
        let mut absent = stream(103, 1030, app);
        absent["info"]["props"]
            .as_object_mut()
            .unwrap()
            .remove("media.role");
        let g = json!([owned, call, unknown, absent, stream(104, 1040, app)]);
        let apps = vec![(app.to_string(), sink.to_string())];
        assert_eq!(
            app_stream_moves(&bytes(&g), "default", &apps).unwrap(),
            vec![(1040, sink.to_string())]
        );
    }
}

//! Worker protocol v1 as seen from the runtime (docs/linux-preview.md, "Worker protocol v1").
//! Every worker line is parsed strictly; anything unexpected is a protocol violation.
use serde::Deserialize;
use serde_json::Value;

pub const PROTOCOL: u64 = 1;
/// One NDJSON line in either direction.
pub const MAX_LINE: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Ready {
    pub protocol: u64,
    pub libpipewire: String,
    pub server: String,
    pub rate: u32,
    pub quantum: u32,
    pub quantum_limit: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Level {
    pub key: String,
    pub peak: f64,
    pub rms: f64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedLink {
    pub key: String,
    pub code: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Applied {
        revision: u64,
    },
    Levels(Vec<Level>),
    /// `links` done; keys whose link could not be created.
    Links(Vec<FailedLink>),
    Done,
    Failed {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Ready(Ready),
    Fatal {
        code: String,
        message: String,
    },
    Reply {
        id: u64,
        reply: Reply,
    },
    Endpoint {
        key: String,
        state: String,
        reason: Option<String>,
    },
    ForeignLink {
        key: String,
        side: String,
        removals: u64,
        silenced: bool,
    },
    Rate {
        rate: u32,
    },
    Xruns {
        count: u64,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fatal {
    code: String,
    #[serde(default)]
    message: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    key: String,
    state: String,
    #[serde(default)]
    reason: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Foreign {
    key: String,
    side: String,
    removals: u64,
    silenced: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    rate: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Xruns {
    count: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ok_ {
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    frame: Option<u64>,
    #[serde(default)]
    levels: Option<Vec<Level>>,
    #[serde(default)]
    failed: Option<Vec<FailedLink>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Failed {
    code: String,
    #[serde(default)]
    message: String,
}

fn strict<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| e.to_string())
}

pub fn parse(line: &[u8]) -> Result<Message, String> {
    let mut value: serde_json::Map<String, Value> =
        serde_json::from_slice(line).map_err(|e| format!("not a JSON object: {e}"))?;
    if let Some(event) = value.remove("event") {
        let rest = Value::Object(value);
        return match event.as_str() {
            Some("ready") => strict(rest).map(Message::Ready),
            Some("fatal") => strict::<Fatal>(rest).map(|f| Message::Fatal {
                code: f.code,
                message: f.message,
            }),
            Some("endpoint") => strict::<Endpoint>(rest).map(|e| Message::Endpoint {
                key: e.key,
                state: e.state,
                reason: e.reason,
            }),
            Some("foreign-link") => strict::<Foreign>(rest).and_then(|f| {
                if f.side != "input" && f.side != "output" {
                    return Err(format!("unknown foreign-link side {}", f.side));
                }
                Ok(Message::ForeignLink {
                    key: f.key,
                    side: f.side,
                    removals: f.removals,
                    silenced: f.silenced,
                })
            }),
            Some("rate") => strict::<Rate>(rest).map(|r| Message::Rate { rate: r.rate }),
            Some("xruns") => strict::<Xruns>(rest).map(|x| Message::Xruns { count: x.count }),
            _ => Err(format!("unknown event {event}")),
        };
    }
    let id = value
        .remove("reply")
        .and_then(|v| v.as_u64())
        .ok_or("expected an event or a numeric reply id")?;
    let ok = value
        .remove("ok")
        .and_then(|v| v.as_bool())
        .ok_or("reply without boolean ok")?;
    let rest = Value::Object(value);
    let reply = if ok {
        let ok: Ok_ = strict(rest)?;
        let _ = ok.frame;
        match (ok.revision, ok.levels, ok.failed) {
            (Some(revision), None, None) => Reply::Applied { revision },
            (None, Some(levels), None) => Reply::Levels(levels),
            (None, None, Some(failed)) => Reply::Links(failed),
            (None, None, None) => Reply::Done,
            _ => return Err("reply mixes revision, levels and failed".into()),
        }
    } else {
        let failed: Failed = strict(rest)?;
        Reply::Failed {
            code: failed.code,
            message: failed.message,
        }
    };
    Ok(Message::Reply { id, reply })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_worker_message() {
        let ready = br#"{"event":"ready","protocol":1,"libpipewire":"1.0.5","server":"1.0.5","rate":48000,"quantum":1024,"quantumLimit":8192}"#;
        assert!(matches!(parse(ready), Ok(Message::Ready(r)) if r.rate == 48000));
        assert_eq!(
            parse(br#"{"reply":3,"ok":true,"revision":7,"frame":1024}"#),
            Ok(Message::Reply {
                id: 3,
                reply: Reply::Applied { revision: 7 }
            })
        );
        assert_eq!(
            parse(br#"{"reply":4,"ok":false,"code":"apply-timeout"}"#),
            Ok(Message::Reply {
                id: 4,
                reply: Reply::Failed {
                    code: "apply-timeout".into(),
                    message: String::new()
                }
            })
        );
        assert!(matches!(
            parse(br#"{"reply":5,"ok":true,"levels":[{"key":"output:a","peak":0.5,"rms":0.25}]}"#),
            Ok(Message::Reply { id: 5, reply: Reply::Levels(l) }) if l.len() == 1
        ));
        assert_eq!(
            parse(br#"{"reply":6,"ok":true}"#),
            Ok(Message::Reply {
                id: 6,
                reply: Reply::Done
            })
        );
        assert!(matches!(
            parse(
                br#"{"event":"endpoint","key":"output:o","state":"error","reason":"foreign-link"}"#
            ),
            Ok(Message::Endpoint { .. })
        ));
        assert!(matches!(
            parse(br#"{"event":"rate","rate":44100}"#),
            Ok(Message::Rate { rate: 44100 })
        ));
        assert!(matches!(
            parse(br#"{"event":"foreign-link","key":"output:o","side":"output","removals":3,"silenced":true}"#),
            Ok(Message::ForeignLink { removals: 3, silenced: true, .. })
        ));
        assert!(matches!(
            parse(br#"{"reply":7,"ok":true,"failed":[{"key":"output:o","code":"unsupported-layout"}]}"#),
            Ok(Message::Reply { id: 7, reply: Reply::Links(f) }) if f.len() == 1
        ));
    }

    #[test]
    fn rejects_unknown_or_malformed_messages() {
        for line in [
            &br#"{"event":"ready","protocol":1}"#[..],
            br#"{"event":"surprise"}"#,
            br#"{"event":"foreign-link","key":"k","side":"sideways","removals":1,"silenced":false}"#,
            br#"{"reply":1,"ok":true,"revision":1,"extra":true}"#,
            br#"{"reply":"1","ok":true}"#,
            br#"{"ok":true}"#,
            br#"[1]"#,
            b"not json",
        ] {
            assert!(parse(line).is_err(), "{}", String::from_utf8_lossy(line));
        }
    }
}

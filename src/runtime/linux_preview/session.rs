//! Binding (W4) interface. TEMPORARY stub until `mixyard-w4-binding` lands the real
//! session snapshot resolver: every device UID resolves as missing, so no capture or
//! playback link can be made (fail closed).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An `Audio/Source` (microphone) for a capture link.
    Capture,
    /// An `Audio/Sink` for a playback link.
    Playback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    Ready { node_serial: u64, node_name: String },
    Missing,
    Ambiguous,
}

/// One bounded, non-blocking resolution. Results are in the order of the request.
pub trait Resolve {
    fn poll(&mut self) -> Result<Option<Vec<Bound>>, &'static str>;
}

struct AllMissing(usize);
impl Resolve for AllMissing {
    fn poll(&mut self) -> Result<Option<Vec<Bound>>, &'static str> {
        Ok(Some(vec![Bound::Missing; self.0]))
    }
}

pub fn start_resolve(wants: Vec<(Kind, String)>) -> Result<Box<dyn Resolve>, &'static str> {
    Ok(Box::new(AllMissing(wants.len())))
}

//! The live effects rack ([`mixyard::dsp::rack`]) as a filter: input gain, low cut, gate, EQ,
//! compressor, delay and limiter in one node, so nothing is relinked when a stage is switched and a
//! preset arrives as one set of values.

use crate::servers::http_server::MeterEvent;
use crate::{APP_ID, APP_NAME, APP_NAME_ID};
use anyhow::{Result, anyhow, bail};
use mixyard::dsp::rack::{Kind, Levels, PARAM_COUNT, PARAMS, PRESETS, Rack, Values, fit, id};
use pipeweaver_pipewire::{
    AtomicF32, FilterHandler, FilterProcessor, FilterProperties, MediaClass, ParamSeq,
};
use pipeweaver_shared::{
    EffectLevels, EffectPreset, FilterProperty, FilterState, FilterValue, FilterValueSet,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use ulid::Ulid;

/// The filter's identifier in the status, as [`pipeweaver_profile::PWVFilters`] writes it.
pub(crate) const EFFECTS: &str = "Effects";

/// How often the UI gets the levels: often enough to set a threshold by eye.
const PUBLISH_EVERY: Duration = Duration::from_millis(50);

fn number(value: &FilterValue) -> Option<f32> {
    match value {
        FilterValue::Bool(on) => Some(f32::from(u8::from(*on))),
        FilterValue::Float32(value) => Some(*value),
        FilterValue::Int32(value) => Some(*value as f32),
        FilterValue::UInt32(value) => Some(*value as f32),
        FilterValue::UInt8(value) => Some(f32::from(*value)),
        FilterValue::String(_) | FilterValue::Enum(..) => None,
    }
}

/// The value of parameter `id` in the type the status and the profile have it in.
fn typed(id: usize, value: f32) -> FilterValue {
    if PARAMS[id].kind == Kind::Switch {
        FilterValue::Bool(value >= 0.5)
    } else {
        FilterValue::Float32(value)
    }
}

/// `value` in the parameter's own type, or why the parameter does not take it.
pub(crate) fn check(id: u32, value: &FilterValue) -> Result<FilterValue> {
    let index = id as usize;
    let param = PARAMS
        .get(index)
        .ok_or_else(|| anyhow!("The effects have no parameter {id}"))?;
    let Some(number) = number(value) else {
        bail!("{} takes a number", param.name);
    };
    if !(param.min..=param.max).contains(&number) {
        let unit = param.kind.unit();
        bail!(
            "{} goes from {} to {} {unit}",
            param.name,
            param.min,
            param.max
        );
    }
    Ok(typed(index, number))
}

/// The values saved in a profile. A missing, unknown or unusable one gives the default.
pub(crate) fn from_profile(saved: &HashMap<String, FilterValue>) -> Values {
    let mut values = Values::default();
    for (id, param) in PARAMS.iter().enumerate() {
        if let Some(value) = saved.get(param.symbol).and_then(number) {
            values.set(id, value);
        }
    }
    values
}

pub(crate) fn to_profile(values: &Values) -> HashMap<String, FilterValue> {
    (PARAMS.iter().enumerate())
        .map(|(id, param)| (param.symbol.to_string(), typed(id, values.get(id))))
        .collect()
}

pub(crate) fn from_parameters(parameters: &[FilterProperty]) -> Values {
    let mut values = Values::default();
    for param in parameters {
        if let (true, Some(value)) = ((param.id as usize) < PARAM_COUNT, number(&param.value)) {
            values.set(param.id as usize, value);
        }
    }
    values
}

pub(crate) fn to_values(values: &Values) -> Vec<FilterValueSet> {
    (0..PARAM_COUNT)
        .map(|id| FilterValueSet {
            id: id as u32,
            value: typed(id, values.get(id)),
        })
        .collect()
}

pub(crate) fn presets() -> Vec<EffectPreset> {
    PRESETS
        .iter()
        .map(|preset| {
            let mut values = to_profile(&preset.apply(&Values::default()));
            values.remove(PARAMS[id::INPUT_GAIN].symbol);
            EffectPreset {
                id: preset.id.into(),
                name: preset.name.into(),
                description: preset.description.into(),
                microphone: preset.microphone,
                values,
            }
        })
        .collect()
}

/// The largest levels the process callback measured since they were last taken.
#[derive(Default)]
pub(crate) struct LevelStore {
    /// Each level as its bits after [`Self::OFFSET`], which makes it positive and its bits ordered
    /// like the values; 0 while nothing was measured.
    held: [AtomicU32; 7],
}

impl LevelStore {
    const OFFSET: f32 = 1000.0;

    /// Lock-free and allocation-free: for the process callback.
    fn raise(&self, levels: &Levels) {
        let levels = [
            levels.input,
            levels.gate,
            levels.compressor,
            levels.output,
            levels.gate_reduction,
            levels.compressor_reduction,
            levels.limiter_reduction,
        ];
        for (held, level) in self.held.iter().zip(levels) {
            held.fetch_max((level + Self::OFFSET).to_bits(), Ordering::Relaxed);
        }
    }

    pub(crate) fn take(&self) -> Option<EffectLevels> {
        // The callback may be half way through a reading: what it has not stored yet comes with
        // the next one, and what it has is not lost.
        let bits = self
            .held
            .each_ref()
            .map(|held| held.swap(0, Ordering::Relaxed));
        if bits == [0; 7] {
            return None;
        }
        let nothing = EffectLevels::default();
        let mut levels = [
            nothing.input,
            nothing.gate,
            nothing.compressor,
            nothing.output,
            nothing.gate_reduction,
            nothing.compressor_reduction,
            nothing.limiter_reduction,
        ];
        for (level, bits) in levels.iter_mut().zip(bits) {
            if bits != 0 {
                *level = f32::from_bits(bits) - Self::OFFSET;
            }
        }
        let [
            input,
            gate,
            compressor,
            output,
            gate_reduction,
            compressor_reduction,
            limiter_reduction,
        ] = levels;
        Some(EffectLevels {
            input,
            gate,
            compressor,
            output,
            gate_reduction,
            compressor_reduction,
            limiter_reduction,
        })
    }
}

/// How far back a client can ask for levels.
const HISTORY: Duration = Duration::from_secs(61);

/// What the daemon shares with a running rack besides its values: its levels, and the order to
/// forget held sound.
#[derive(Default)]
pub(crate) struct EffectHandle {
    /// Counts the orders to forget the sound the delay and the look-ahead hold.
    flushes: AtomicU32,
    measured: LevelStore,
    /// The levels of each interval of [`PUBLISH_EVERY`]. The process callback never touches it.
    history: Mutex<VecDeque<(Instant, EffectLevels)>>,
}

impl EffectHandle {
    /// From its next cycle the rack plays nothing it heard before.
    pub(crate) fn flush(&self) {
        self.flushes.fetch_add(1, Ordering::Release);
    }

    fn remember(&self, now: Instant, levels: EffectLevels) {
        let mut history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
        history.push_back((now, levels));
        while (history.front()).is_some_and(|(at, _)| now.duration_since(*at) > HISTORY) {
            history.pop_front();
        }
    }

    /// The largest of each level in the last `span`. Any number of clients can ask, each for its
    /// own span.
    pub(crate) fn highest(&self, span: Duration) -> EffectLevels {
        let now = Instant::now();
        let history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
        (history.iter().rev())
            .take_while(|(at, _)| now.duration_since(*at) <= span)
            .fold(EffectLevels::default(), |a, (_, b)| EffectLevels {
                input: a.input.max(b.input),
                gate: a.gate.max(b.gate),
                compressor: a.compressor.max(b.compressor),
                output: a.output.max(b.output),
                gate_reduction: a.gate_reduction.max(b.gate_reduction),
                compressor_reduction: a.compressor_reduction.max(b.compressor_reduction),
                limiter_reduction: a.limiter_reduction.max(b.limiter_reduction),
            })
    }
}

/// Keeps the levels, and sends them to the meter sockets while there are any, until the filter is
/// gone.
pub(crate) async fn publish(
    meters: Weak<EffectHandle>,
    id: Ulid,
    sender: broadcast::Sender<MeterEvent>,
) {
    let mut tick = tokio::time::interval(PUBLISH_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Some(meters) = meters.upgrade() else {
            break;
        };
        if let Some(effects) = meters.measured.take() {
            meters.remember(Instant::now(), effects);
            if sender.receiver_count() > 0 {
                let _ = sender.send(MeterEvent::Effects { id, effects });
            }
        }
    }
}

struct EffectsShared {
    seq: ParamSeq,
    values: [AtomicF32; PARAM_COUNT],
}

/// The control side.
struct EffectsFilter {
    shared: Arc<EffectsShared>,
}

impl FilterHandler for EffectsFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        (0..PARAM_COUNT as u32)
            .map(|id| self.get_property(id))
            .collect()
    }

    fn get_property(&self, id: u32) -> FilterProperty {
        let index = id as usize;
        let param = &PARAMS[index];
        FilterProperty {
            id,
            name: param.name.into(),
            symbol: param.symbol.into(),
            value: typed(index, self.shared.values[index].load()),
            min: param.min,
            max: param.max,
            is_input: false,
            enum_def: None,
        }
    }

    fn set_property(&mut self, id: u32, value: FilterValue) -> Result<String> {
        let value = number(&check(id, &value)?).unwrap_or_default();
        let _write = self.shared.seq.write();
        self.shared.values[id as usize].store(fit(id as usize, value));
        Ok(PARAMS[id as usize].symbol.into())
    }

    fn set_properties(&mut self, values: Vec<(u32, FilterValue)>) -> Result<()> {
        // One set for the process callback (see ParamSeq).
        let shared = self.shared.clone();
        let _write = shared.seq.write();
        for (id, value) in values {
            self.set_property(id, value)?;
        }
        Ok(())
    }
}

/// The process callback's side.
struct EffectsProcessor {
    shared: Arc<EffectsShared>,
    seen: u32,
    rack: Rack,
    meters: Arc<EffectHandle>,
    flushes: u32,
}

impl FilterProcessor for EffectsProcessor {
    fn set_rate(&mut self, rate: u32) {
        self.rack.set_rate(rate);
    }

    fn process_samples(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let shared = &self.shared;
        if let Some(values) = shared.seq.read_newer(&mut self.seen, || {
            let mut values = Values::default();
            for (id, value) in shared.values.iter().enumerate() {
                values.set(id, value.load());
            }
            values
        }) {
            self.rack.set(values);
        }
        let flushes = self.meters.flushes.load(Ordering::Acquire);
        if flushes != self.flushes {
            self.flushes = flushes;
            self.rack.flush();
        }
        self.rack.process(inputs, outputs);
        let levels = self.rack.take_levels();
        self.meters.measured.raise(&levels);
    }
}

pub(crate) fn filter_effects(
    id: Ulid,
    name: String,
    saved: HashMap<String, FilterValue>,
    rate: u32,
    meters: Arc<EffectHandle>,
) -> Result<(String, FilterProperties), FilterState> {
    let (callback, processor) = create(&from_profile(&saved), rate, meters);
    let props = FilterProperties {
        filter_id: id,
        filter_name: EFFECTS.into(),
        filter_nick: EFFECTS.into(),
        filter_description: format!("{APP_NAME_ID}/{}", name.to_lowercase().replace(' ', "-")),
        class: MediaClass::Duplex,
        app_id: APP_ID.to_string(),
        app_name: APP_NAME.to_string(),
        linger: false,
        callback: Box::new(callback),
        processor: Box::new(processor),
        ready_sender: None,
    };
    Ok((EFFECTS.into(), props))
}

fn create(
    values: &Values,
    rate: u32,
    meters: Arc<EffectHandle>,
) -> (EffectsFilter, EffectsProcessor) {
    let shared = Arc::new(EffectsShared {
        seq: ParamSeq::default(),
        values: std::array::from_fn(|id| AtomicF32::new(values.get(id))),
    });
    (
        EffectsFilter {
            shared: shared.clone(),
        },
        EffectsProcessor {
            shared,
            seen: 0,
            rack: Rack::new(rate, *values),
            meters,
            flushes: 0,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_keeps_every_value_and_survives_a_bad_one() {
        let mut values = PRESETS[0].apply(&Values::default());
        values.set(id::INPUT_GAIN, 7.5);
        assert_eq!(from_profile(&to_profile(&values)), values);

        let saved = HashMap::from([
            ("comp_ratio".to_string(), FilterValue::Float32(9000.0)),
            ("eq_on".to_string(), FilterValue::String("yes".into())),
            ("a_later_version".to_string(), FilterValue::Bool(true)),
        ]);
        let loaded = from_profile(&saved);
        assert_eq!(loaded.get(id::COMP_RATIO), PARAMS[id::COMP_RATIO].max);
        assert!(!loaded.is_on(id::EQ_ON));
    }

    #[test]
    fn a_value_out_of_range_or_of_the_wrong_kind_is_refused_with_the_range() {
        let ratio = id::COMP_RATIO as u32;
        let error = check(ratio, &FilterValue::Float32(90.0)).unwrap_err();
        assert_eq!(error.to_string(), "Compressor ratio goes from 1 to 20 ");
        assert!(check(ratio, &FilterValue::Float32(f32::NAN)).is_err());
        assert!(check(ratio, &FilterValue::String("4".into())).is_err());
        assert!(check(PARAM_COUNT as u32, &FilterValue::Bool(true)).is_err());
        assert!(matches!(
            check(id::EQ_ON as u32, &FilterValue::Float32(1.0)),
            Ok(FilterValue::Bool(true))
        ));
    }

    #[test]
    fn levels_are_the_largest_since_they_were_taken() {
        let store = LevelStore::default();
        assert_eq!(store.take(), None);
        for input in [-90.0, -12.5, -40.0] {
            store.raise(&Levels {
                input,
                ..Levels::default()
            });
        }
        let levels = store.take().unwrap();
        assert!((levels.input + 12.5).abs() < 1e-3);
        assert_eq!(levels.gate_reduction, 0.0);
        assert_eq!(store.take(), None);
    }

    #[test]
    fn a_half_stored_reading_is_not_lost() {
        let store = LevelStore::default();
        store.held[0].store((-6.0 + LevelStore::OFFSET).to_bits(), Ordering::Relaxed);
        let levels = store.take().unwrap();
        assert_eq!((levels.input, levels.output), (-6.0, -120.0));
    }

    #[test]
    fn every_client_gets_the_levels_of_its_own_span() {
        let handle = EffectHandle::default();
        let now = Instant::now();
        let bang = |input| EffectLevels {
            input,
            ..EffectLevels::default()
        };
        let ago = |seconds| now.checked_sub(Duration::from_secs(seconds)).unwrap();
        handle.remember(ago(20), bang(-3.0));
        handle.remember(ago(2), bang(-20.0));
        for _ in 0..2 {
            assert_eq!(handle.highest(Duration::from_secs(30)).input, -3.0);
            assert_eq!(handle.highest(Duration::from_secs(5)).input, -20.0);
        }
        assert_eq!(handle.highest(Duration::from_millis(10)).input, -120.0);
        // Only what can be asked for is kept.
        handle.remember(now + Duration::from_secs(50), bang(-30.0));
        assert_eq!(handle.history.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_flushed_rack_plays_nothing_it_heard_before() {
        let mut values = Values::default();
        values.set(id::DELAY_ON, 1.0);
        values.set(id::DELAY_TIME, 5.0);
        values.set(id::DELAY_FEEDBACK, 90.0);
        let handle = Arc::<EffectHandle>::default();
        let (_filter, mut processor) = create(&values, 48_000, handle.clone());
        let mut run = |sample: f32| {
            let input = [sample; 1024];
            let (mut left, mut right) = ([0.0_f32; 1024], [0.0_f32; 1024]);
            processor.process_samples(&[&input, &input], &mut [&mut left, &mut right]);
            left.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()))
        };
        run(0.5);
        assert!(run(0.0) > 0.1, "the repeats go on");
        handle.flush();
        assert_eq!(run(0.0), 0.0);
    }

    #[test]
    fn the_callback_takes_a_preset_as_one_set() {
        let meters = Arc::<EffectHandle>::default();
        let (mut filter, mut processor) = create(&Values::default(), 48_000, meters);
        let input = [0.5_f32; 512];
        let mut left = [0.0_f32; 512];
        let mut right = [0.0_f32; 512];
        let mut run = |processor: &mut EffectsProcessor| {
            processor.process_samples(&[&input, &input], &mut [&mut left, &mut right]);
            left[511]
        };
        assert_eq!(run(&mut processor), 0.5);
        let shared = filter.shared.clone();
        let batch = shared.seq.write();
        filter
            .set_property(id::INPUT_GAIN as u32, FilterValue::Float32(6.0))
            .unwrap();
        assert_eq!(run(&mut processor), 0.5, "a cycle saw half a batch");
        drop(batch);
        for _ in 0..20 {
            run(&mut processor);
        }
        assert!((run(&mut processor) - 0.5 * 10f32.powf(0.3)).abs() < 1e-3);
    }
}

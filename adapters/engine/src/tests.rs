use super::*;
use serde_json::{json, Value};
use sha2::Digest;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Tracked;
thread_local! { static HEAP: Cell<Option<usize>> = const { Cell::new(None) }; }
fn record() {
    let _ = HEAP.try_with(|n| {
        if let Some(v) = n.get() {
            n.set(Some(v + 1));
        }
    });
}
unsafe impl GlobalAlloc for Tracked {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        record();
        System.alloc(l)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        record();
        System.alloc_zeroed(l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        record();
        System.realloc(p, l, n)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        record();
        System.dealloc(p, l)
    }
}
#[global_allocator]
static ALLOCATOR: Tracked = Tracked;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/owned-common-clock.json")).unwrap()
}
struct Owned(*mut MxHost);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            mx_host_destroy(self.0);
        }
    }
}
fn create(value: Value) -> Owned {
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut host = ptr::null_mut();
    let mut error = [0i8; 4096];
    let status = unsafe {
        mx_host_create(
            bytes.as_ptr(),
            bytes.len(),
            &mut host,
            error.as_mut_ptr(),
            error.len(),
        )
    };
    assert_eq!(
        status,
        MX_OK,
        "{}",
        unsafe { std::ffi::CStr::from_ptr(error.as_ptr()) }.to_string_lossy()
    );
    Owned(host)
}
fn rejected(value: Value) {
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut host = ptr::null_mut();
    let mut error = [0i8; 4096];
    assert_ne!(
        unsafe {
            mx_host_create(
                bytes.as_ptr(),
                bytes.len(),
                &mut host,
                error.as_mut_ptr(),
                error.len(),
            )
        },
        MX_OK
    );
    assert!(host.is_null());
    assert_ne!(error[0], 0);
}
fn stamp(sequence: u64) -> MxStamp {
    let now = 100 + sequence * 50_000;
    MxStamp {
        generation: 7,
        revision: 1,
        clock_id: 11,
        sequence,
        first_frame: sequence * 2,
        captured_ns: now,
        deadline_ns: now + 1_000_000,
    }
}
fn bytes(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn blocks() -> [Vec<u8>; 3] {
    [
        bytes(&[0.9; 4]),
        bytes(&[0.2, -0.2, 0.4, -0.4]),
        bytes(&[0.4, -0.4, 0.8, -0.8]),
    ]
}
fn inputs(data: &[Vec<u8>; 3], stamp: MxStamp) -> [MxInput; 3] {
    std::array::from_fn(|i| MxInput {
        bytes: data[i].as_ptr(),
        byte_count: data[i].len(),
        encoding: 2,
        sample_rate_hz: 48_000,
        channels: 2,
        stamp,
    })
}
fn run(host: &Owned, sequence: u64, input: &[MxInput; 3]) -> i32 {
    let s = stamp(sequence);
    unsafe { mx_host_process(host.0, s.captured_ns, s, 2, input.as_ptr(), input.len()) }
}
fn output(host: &Owned, index: usize) -> Vec<f64> {
    let mut pointer = ptr::null();
    let mut count = 0;
    assert_eq!(
        unsafe { mx_host_output(host.0, index, &mut pointer, &mut count) },
        MX_OK
    );
    unsafe { slice::from_raw_parts(pointer, count).to_vec() }
}
fn inactive(host: &Owned, index: usize) {
    let mut pointer = std::ptr::dangling::<f64>();
    let mut count = 99;
    assert_eq!(
        unsafe { mx_host_output(host.0, index, &mut pointer, &mut count) },
        MX_INACTIVE
    );
    assert!(pointer.is_null());
    assert_eq!(count, 0);
}

#[test]
fn actual_ffi_port_contract_private_exclusion_mix_minus_and_output_dsp() {
    let value = fixture();
    let host = create(value.clone());
    assert_eq!(unsafe { mx_host_source_count(host.0) }, 3);
    assert_eq!(unsafe { mx_host_output_count(host.0) }, 2);
    let mut needed = 0;
    assert_eq!(
        unsafe { mx_host_source_info(host.0, 0, ptr::null_mut(), 0, &mut needed) },
        MX_BUFFER
    );
    let mut buffer = vec![0; needed];
    assert_eq!(
        unsafe { mx_host_source_info(host.0, 0, buffer.as_mut_ptr(), buffer.len(), &mut needed) },
        MX_OK
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&buffer).unwrap(),
        value["sources"][0]
    );
    assert_eq!(
        String::from_utf8(buffer).unwrap(),
        r#"{"observedId":"owned-source-private","encoding":"f64-le","sampleRateHz":48000,"channels":["FL","FR"],"mapping":["FL","FR"]}"#
    );
    let data = blocks();
    let input = inputs(&data, stamp(0));
    assert_eq!(run(&host, 0, &input), MX_OK);
    assert_eq!(output(&host, 0), [0.4, -0.4, 0.8, -0.8]);
    assert_eq!(output(&host, 1), [0.125, -0.125, 0.25, -0.25]);
}

#[test]
fn native_integer_and_float_ingress_retain_precision_without_float32_intermediate() {
    let cases: &[(&str, u32, &[u8], f64)] = &[
        ("s16-le", 3, &[1, 0x40], 0.5 + 2f64.powi(-15)),
        ("s24-le", 4, &[1, 0, 0x40], 0.5 + 2f64.powi(-23)),
        ("s32-le", 5, &[1, 0, 0, 0x40], 0.5 + 2f64.powi(-31)),
        ("f32-le", 1, &[1, 0, 0, 0x3f], 0.5 + 2f64.powi(-24)),
    ];
    for &(encoding, code, packed, expected) in cases {
        let mut value = fixture();
        value["sources"][2]["encoding"] = json!(encoding);
        let host = create(value);
        let mut data = blocks();
        data[2] = packed.repeat(4);
        let mut input = inputs(&data, stamp(0));
        input[2].encoding = code;
        assert_eq!(run(&host, 0, &input), MX_OK);
        assert_eq!(
            output(&host, 0)
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>(),
            vec![expected.to_bits(); 4]
        );
    }
    let host = create(fixture());
    let mut data = blocks();
    let expected = [0.5 + 2f64.powi(-40), -0.0, f64::from_bits(1), -0.5];
    data[2] = bytes(&expected);
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    assert_eq!(
        output(&host, 0)
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        expected.map(f64::to_bits)
    );
}

#[test]
fn source_mix_output_processing_use_one_canonical_graph_and_keep_destination_failures_local() {
    let mut value = fixture();
    let mut chain = value["outputDsp"][1].clone();
    chain["effects"][0]["effect"]["gain"] = json!(2.0);
    value["sourceDsp"][2] = chain.clone();
    chain["effects"][0]["effect"]["gain"] = json!(0.5);
    value["mixDsp"][0] = chain.clone();
    value["outputDsp"][0] = chain;
    let host = create(value);
    let mut data = blocks();
    data[1] = bytes(&[0.25; 4]);
    data[2] = bytes(&[0.25; 4]);
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    assert_eq!(output(&host, 0), [0.125; 4]);
    assert_eq!(output(&host, 1), [0.15625; 4]);
    let mut value = fixture();
    value["outputDsp"][1]["effects"][0]["effect"]["gain"] = json!(f64::MAX);
    let host = create(value);
    data[1] = bytes(&[4.0; 4]);
    data[2] = bytes(&[2.0; 4]);
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    assert_eq!(output(&host, 0), [2.0; 4]);
    inactive(&host, 1);
    data[1] = bytes(&[0.2; 4]);
    data[2] = bytes(&[0.5; 4]);
    assert_eq!(run(&host, 1, &inputs(&data, stamp(1))), MX_OK);
    assert_eq!(output(&host, 0), [0.5; 4]);
    inactive(&host, 1);
}

#[test]
fn missing_source_is_silent_and_cannot_resume_without_new_admission() {
    let host = create(fixture());
    let data = blocks();
    let mut input = inputs(&data, stamp(0));
    input[1].bytes = ptr::null();
    input[1].byte_count = 0;
    assert_eq!(run(&host, 0, &input), MX_OK);
    assert_eq!(output(&host, 0), [0.4, -0.4, 0.8, -0.8]);
    assert_eq!(output(&host, 1), [0.1, -0.1, 0.2, -0.2]);
    assert_eq!(run(&host, 1, &inputs(&data, stamp(1))), MX_STALE);
    inactive(&host, 0);
    inactive(&host, 1);
}

#[test]
fn source_loss_discards_derived_mix_and_output_effect_tails() {
    let mut value = fixture();
    let mut delay = value["outputDsp"][1].clone();
    delay["effects"][0]["effect"] =
        json!({"kind":"delay","frames":2,"wet":1.0,"dry":0.0,"feedback":0.0});
    value["mixDsp"][0] = delay.clone();
    value["outputDsp"][0] = delay;
    let host = create(value);
    let data = blocks();
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    for sequence in 1..4 {
        let mut input = inputs(&data, stamp(sequence));
        input[2].bytes = ptr::null();
        input[2].byte_count = 0;
        HEAP.with(|n| n.set(Some(0)));
        assert_eq!(run(&host, sequence, &input), MX_OK);
        let operations = HEAP.with(|n| n.replace(None).unwrap());
        assert_eq!(
            operations, 0,
            "derived history reset must remain callback-safe"
        );
        assert_eq!(
            output(&host, 0),
            [0.0; 4],
            "a lost source must not reappear through retained derived effects"
        );
        assert_eq!(output(&host, 1), [0.025, -0.025, 0.05, -0.05]);
    }
}

#[test]
fn malformed_stale_expired_or_regressing_data_clears_all_retained_audio() {
    for mode in 0..8 {
        let host = create(fixture());
        let mut data = blocks();
        assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
        if mode == 4 {
            data[0] = bytes(&[f64::NAN; 4]);
        } // Even private/unrouted input validates.
        let mut input = inputs(&data, stamp(1));
        match mode {
            0 => input[2].encoding = 1,
            1 => input[2].byte_count -= 1,
            2 => input[2].stamp.generation += 1,
            3 => input[2].stamp.deadline_ns = 0,
            5 => input[2].stamp.captured_ns = 99,
            6 => input[2].sample_rate_hz = 44_100,
            7 => input[2].channels = 1,
            _ => {}
        }
        assert_ne!(run(&host, 1, &input), MX_OK);
        inactive(&host, 0);
        inactive(&host, 1);
        assert_eq!(run(&host, 2, &inputs(&data, stamp(2))), MX_INACTIVE);
    }
}

#[test]
fn policy_endpoint_format_budget_and_consent_reject_before_any_native_activation() {
    for mode in 0..6 {
        let mut value = fixture();
        match mode {
            0 => value["sources"][2]["observedId"] = json!("different-actual-endpoint"),
            1 => value["inventory"]["sources"][2]["origin"] = json!("mixyard-producer"),
            2 => value["sources"][2]["mapping"] = json!(["FR", "FL"]),
            3 => value["sources"][2]["channels"] = json!(["FL", "FL"]),
            4 => value["limits"]["maxTotalBytes"] = json!(1),
            _ => value["outputDsp"][1]["format"]["sampleRateHz"] = json!(44_100),
        }
        rejected(value);
    }
    let mut value = fixture();
    let mic = json!({"kind":"mic","deviceUid":"owned-synthetic-input"});
    value["config"]["sources"][0]["selector"] = mic.clone();
    value["inventory"]["sources"][0]["selector"] = mic;
    value["config"]["sends"][0]["gain"] = json!(0.5);
    value["config"]["sends"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source":"private","mix":"call","gain":0.1}));
    value["limits"]["maxSends"] = json!(4);
    let target = json!({"kind":"device","deviceUid":"owned-null-output"});
    value["config"]["outputs"][0]["target"] = target.clone();
    value["inventory"]["outputs"][0]["target"] = target;
    rejected(value.clone());
    value["config"]["outputs"][0]["allowMicMonitor"] = json!(true);
    drop(create(value)); // Numeric consent comes from the actual caller, not invented OS authority.
}

#[test]
fn callback_success_failure_and_revoke_have_no_heap_operations() {
    let host = create(fixture());
    let data = blocks();
    let mut input = inputs(&data, stamp(0));
    HEAP.with(|n| n.set(Some(0)));
    for sequence in 0..512 {
        let s = stamp(sequence);
        for i in &mut input {
            i.stamp = s;
        }
        assert_eq!(run(&host, sequence, &input), MX_OK);
        let mut p = ptr::null();
        let mut count = 0;
        assert_eq!(
            unsafe { mx_host_output(host.0, 0, &mut p, &mut count) },
            MX_OK
        );
        assert_eq!(count, 4);
        assert_eq!(unsafe { *p }, 0.4);
    }
    let missing = stamp(512);
    for i in &mut input {
        i.stamp = missing;
    }
    input[1].bytes = ptr::null();
    input[1].byte_count = 0;
    assert_eq!(run(&host, 512, &input), MX_OK);
    let mut s = stamp(513);
    s.revision += 1;
    assert_eq!(
        unsafe { mx_host_process(host.0, s.captured_ns, s, 2, input.as_ptr(), 3) },
        MX_STALE
    );
    unsafe {
        mx_host_revoke(host.0);
    }
    let operations = HEAP.with(|n| n.replace(None).unwrap());
    assert_eq!(operations, 0);
    inactive(&host, 0);
}

fn attested(host: &Owned, index: usize) -> (Vec<u8>, Value) {
    let mut needed = 0;
    assert_eq!(
        unsafe {
            attestation::mx_host_output_attestation_v1(
                host.0,
                index,
                ptr::null_mut(),
                0,
                &mut needed,
            )
        },
        MX_BUFFER
    );
    let mut bytes = vec![0; needed];
    assert_eq!(
        unsafe {
            attestation::mx_host_output_attestation_v1(
                host.0,
                index,
                bytes.as_mut_ptr(),
                bytes.len(),
                &mut needed,
            )
        },
        MX_OK
    );
    let value = serde_json::from_slice(&bytes).unwrap();
    (bytes, value)
}
fn contributor_ids(value: &Value) -> Vec<&str> {
    value["contributors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["binding"]["observedId"].as_str().unwrap())
        .collect()
}
#[test]
fn per_output_union_matches_actual_call_record_policy_and_pcm() {
    let request = fixture();
    let request_bytes = serde_json::to_vec(&request).unwrap();
    let host = create(request);
    let (_, call) = attested(&host, 0);
    let (_, record) = attested(&host, 1);
    assert_eq!(contributor_ids(&call), ["owned-source-shared"]);
    assert_eq!(
        contributor_ids(&record),
        ["owned-source-return", "owned-source-shared"]
    );
    assert_eq!(call["requestSha256"], attestation::digest(&request_bytes));
    assert_eq!(call["scope"], "compiled-plan-metadata");
    assert_eq!(call["generation"], 7);
    assert_eq!(call["revision"], 1);
    assert_eq!(call["inventoryRevision"], 1);
    assert_eq!(call["clockId"], 11);
    assert_eq!(call["output"]["observedId"], "owned-consumer-call");
    assert_eq!(call["contributors"][0]["sourceIndex"], 2);
    assert_eq!(call["contributors"][0]["origin"], "external");
    assert_eq!(call["planSha256"], record["planSha256"]);
    assert_eq!(call["dspSnapshotSha256"], record["dspSnapshotSha256"]);
    let data = blocks();
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    assert_eq!(output(&host, 0), [0.4, -0.4, 0.8, -0.8]);
    assert_eq!(output(&host, 1), [0.125, -0.125, 0.25, -0.25]);
}
#[test]
fn muted_and_zero_gain_dependencies_are_never_removed_from_union() {
    let mut value = fixture();
    value["config"]["sends"][0]["mute"] = json!(true);
    value["config"]["sends"][0]["gain"] = json!(0);
    value["config"]["sends"][2]["gain"] = json!(0);
    let host = create(value);
    assert_eq!(
        contributor_ids(&attested(&host, 0).1),
        ["owned-source-shared"]
    );
    assert_eq!(
        contributor_ids(&attested(&host, 1).1),
        ["owned-source-return", "owned-source-shared"]
    );
    let data = blocks();
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    assert_eq!(output(&host, 0), [0.0; 4]);
}
#[test]
fn unknown_dependency_is_unavailable_but_unreachable_missing_source_is_irrelevant() {
    let mut value = fixture();
    value["inventory"]["sources"]
        .as_array_mut()
        .unwrap()
        .remove(2);
    value["sources"][2] = Value::Null;
    let host = create(value);
    let mut needed = 99;
    let mut untouched = [77u8; 64];
    assert_eq!(
        unsafe {
            attestation::mx_host_output_attestation_v1(
                host.0,
                0,
                untouched.as_mut_ptr(),
                64,
                &mut needed,
            )
        },
        MX_UNAVAILABLE
    );
    assert_eq!(needed, 0);
    assert_eq!(untouched, [77; 64]);
    let mut value = fixture();
    value["inventory"]["sources"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    value["sources"][0] = Value::Null;
    let host = create(value);
    assert_eq!(
        contributor_ids(&attested(&host, 0).1),
        ["owned-source-shared"]
    );
}
#[test]
fn packet_binds_instance_output_json_and_exact_engine_stamp_and_errors_clear_it() {
    let host = create(fixture());
    let other = create(fixture());
    let (json, metadata) = attested(&host, 0);
    let (_, other_meta) = attested(&other, 0);
    assert_ne!(metadata["instanceId"], other_meta["instanceId"]);
    let mut packet = attestation::MxOutputPacket {
        samples: std::ptr::dangling(),
        sample_count: 99,
        stamp: stamp(99),
        output_index: 99,
        attestation_sha256: [88; 32],
    };
    assert_eq!(
        unsafe { attestation::mx_host_output_packet_v1(host.0, 0, &mut packet) },
        MX_INACTIVE
    );
    assert!(packet.samples.is_null());
    assert_eq!(packet.sample_count, 0);
    assert_eq!(packet.stamp.generation, 0);
    assert_eq!(packet.attestation_sha256, [0; 32]);
    let data = blocks();
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    HEAP.with(|n| n.set(Some(0)));
    for _ in 0..512 {
        assert_eq!(
            unsafe { attestation::mx_host_output_packet_v1(host.0, 0, &mut packet) },
            MX_OK
        );
    }
    let operations = HEAP.with(|n| n.replace(None).unwrap());
    assert_eq!(operations, 0);
    assert_eq!(packet.output_index, 0);
    assert_eq!(packet.sample_count, 4);
    assert_eq!(
        packet.attestation_sha256,
        <[u8; 32]>::from(sha2::Sha256::digest(&json))
    );
    assert_eq!(packet.stamp.clock_id, 11);
    assert_eq!(packet.stamp.sequence, 0);
    assert_eq!(packet.stamp.first_frame, 0);
    assert_eq!(packet.stamp.captured_ns, stamp(0).captured_ns);
    assert_eq!(packet.stamp.deadline_ns, stamp(0).deadline_ns);
    assert_eq!(
        unsafe { slice::from_raw_parts(packet.samples, packet.sample_count) },
        [0.4, -0.4, 0.8, -0.8]
    );
    assert_eq!(
        unsafe { attestation::mx_host_output_packet_v1(host.0, 1, &mut packet) },
        MX_OK
    );
    assert_eq!(packet.output_index, 1);
    assert_ne!(
        packet.attestation_sha256,
        <[u8; 32]>::from(sha2::Sha256::digest(&json))
    );
    unsafe { mx_host_revoke(host.0) };
    assert_eq!(
        unsafe { attestation::mx_host_output_packet_v1(host.0, 0, &mut packet) },
        MX_INACTIVE
    );
    assert!(packet.samples.is_null());
    assert_eq!(packet.sample_count, 0);
    assert_eq!(packet.attestation_sha256, [0; 32]);
    let mut needed = 99;
    assert_eq!(
        unsafe {
            attestation::mx_host_output_attestation_v1(host.0, 0, ptr::null_mut(), 0, &mut needed)
        },
        MX_INACTIVE
    );
    assert_eq!(needed, 0);
}
#[test]
fn query_short_buffers_never_truncate_and_snapshot_digests_change_independently() {
    let host = create(fixture());
    let (full, initial) = attested(&host, 0);
    let mut bytes = vec![99; full.len() - 1];
    let mut needed = 0;
    assert_eq!(
        unsafe {
            attestation::mx_host_output_attestation_v1(
                host.0,
                0,
                bytes.as_mut_ptr(),
                bytes.len(),
                &mut needed,
            )
        },
        MX_BUFFER
    );
    assert_eq!(needed, full.len());
    assert!(bytes.iter().all(|v| *v == 99));
    let mut value = fixture();
    value["outputDsp"][1]["effects"][0]["effect"]["gain"] = json!(0.25);
    let changed = create(value);
    let (_, changed) = attested(&changed, 0);
    assert_ne!(initial["requestSha256"], changed["requestSha256"]);
    assert_ne!(initial["dspSnapshotSha256"], changed["dspSnapshotSha256"]);
    assert_eq!(initial["planSha256"], changed["planSha256"]);
}

#[test]
fn destination_failure_never_borrows_another_outputs_packet() {
    let mut value = fixture();
    value["outputDsp"][1]["effects"][0]["effect"]["gain"] = json!(f64::MAX);
    let host = create(value);
    let data = [bytes(&[0.5; 4]), bytes(&[8.0; 4]), bytes(&[0.25; 4])];
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    let mut packet = std::mem::MaybeUninit::uninit();
    assert_eq!(
        unsafe { attestation::mx_host_output_packet_v1(host.0, 0, packet.as_mut_ptr()) },
        MX_OK
    );
    assert_eq!(unsafe { *packet.assume_init().samples }, 0.25);
    assert_eq!(
        unsafe { attestation::mx_host_output_packet_v1(host.0, 1, packet.as_mut_ptr()) },
        MX_INACTIVE
    );
    let packet = unsafe { packet.assume_init() };
    assert!(packet.samples.is_null());
    assert_eq!(packet.sample_count, 0);
    assert_eq!(packet.attestation_sha256, [0; 32]);
}
#[test]
fn source_loss_discards_tail_without_shrinking_immutable_packet_union() {
    let mut value = fixture();
    let delay = json!({"name":"retained","format":{"sampleRateHz":48000,"channels":["FL","FR"]},"effects":[{"name":"delay","enabled":true,"effect":{"kind":"delay","frames":4,"wet":1.0,"dry":0.0,"feedback":0.0}}]});
    value["mixDsp"][1] = delay.clone();
    value["outputDsp"][1] = delay;
    let host = create(value);
    let (before, record) = attested(&host, 1);
    assert_eq!(
        contributor_ids(&record),
        ["owned-source-return", "owned-source-shared"]
    );
    let data = blocks();
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    let mut input = inputs(&data, stamp(1));
    input[2].bytes = ptr::null();
    input[2].byte_count = 0;
    assert_eq!(run(&host, 1, &input), MX_OK);
    assert_eq!(output(&host, 0), [0.0; 4]);
    assert_eq!(output(&host, 1), [0.0; 4]);
    assert_eq!(attested(&host, 1).0, before);
    let mut packet = std::mem::MaybeUninit::uninit();
    assert_eq!(
        unsafe { attestation::mx_host_output_packet_v1(host.0, 1, packet.as_mut_ptr()) },
        MX_OK
    );
    let packet = unsafe { packet.assume_init() };
    assert_eq!(packet.stamp.sequence, 1);
    assert_eq!(
        packet.attestation_sha256,
        <[u8; 32]>::from(sha2::Sha256::digest(&before))
    );
}

// ---- Live control and silence-on-missing --------------------------------

/// Fixture routing: output 0 = shared * call send (1.0); output 1 =
/// (shared * 0.5 + return * 0.25) * record output DSP gain 0.5.
const RAMP: usize = 240; // control::ramp_frames(48_000)
const FRAMES: usize = 64; // fixture maxFrames

fn dc(frames: usize, value: f64) -> Vec<u8> {
    bytes(&vec![value; frames * 2])
}
struct Feed<'a> {
    host: &'a Owned,
    sequence: u64,
    frame: u64,
}
impl Feed<'_> {
    fn new(host: &Owned) -> Feed<'_> {
        Feed {
            host,
            sequence: 0,
            frame: 0,
        }
    }
    fn stamp(&self) -> MxStamp {
        let now = 100 + self.sequence * 50_000;
        MxStamp {
            generation: 7,
            revision: 1,
            clock_id: 11,
            sequence: self.sequence,
            first_frame: self.frame,
            captured_ns: now,
            deadline_ns: now + 1_000_000,
        }
    }
    /// One block; `None` passes NULL/0 for that source. Does not allocate.
    fn block(&mut self, frames: usize, data: [Option<&[u8]>; 3]) -> i32 {
        let s = self.stamp();
        let input: [MxInput; 3] = std::array::from_fn(|i| match data[i] {
            Some(bytes) => MxInput {
                bytes: bytes.as_ptr(),
                byte_count: bytes.len(),
                encoding: 2,
                sample_rate_hz: 48_000,
                channels: 2,
                stamp: s,
            },
            None => MxInput {
                bytes: ptr::null(),
                byte_count: 0,
                encoding: 0,
                sample_rate_hz: 0,
                channels: 0,
                stamp: MxStamp::default(),
            },
        });
        let result =
            unsafe { mx_host_process(self.host.0, s.captured_ns, s, frames, input.as_ptr(), 3) };
        self.sequence += 1;
        self.frame += frames as u64;
        result
    }
}
fn control(host: &Owned, request: Value) -> (i32, u64, String) {
    let bytes = serde_json::to_vec(&request).unwrap();
    control_bytes(host, &bytes)
}
fn control_bytes(host: &Owned, bytes: &[u8]) -> (i32, u64, String) {
    let mut sequence = 99;
    let mut error = [0i8; 1024];
    let result = unsafe {
        mx_host_control_v1(
            host.0,
            bytes.as_ptr(),
            bytes.len(),
            &mut sequence,
            error.as_mut_ptr(),
            error.len(),
        )
    };
    let text = unsafe { std::ffi::CStr::from_ptr(error.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    (result, sequence, text)
}
fn applied(host: &Owned) -> (u64, u64) {
    let (mut sequence, mut frame) = (99, 99);
    assert_eq!(
        unsafe { mx_host_control_applied_v1(host.0, &mut sequence, &mut frame) },
        MX_OK
    );
    (sequence, frame)
}
fn send(source: &str, mix: &str, gain: f64, mute: bool) -> Value {
    json!({"sends":[{"source":source,"mix":mix,"gain":gain,"mute":mute}]})
}

#[test]
fn ramp_frames_stay_within_ten_milliseconds() {
    assert_eq!(control::ramp_frames(48_000), RAMP);
    assert_eq!(control::ramp_frames(44_100), 220);
    assert_eq!(control::ramp_frames(1), 1);
    for rate in [8_000u32, 44_100, 48_000, 96_000, 192_000] {
        assert!(control::ramp_frames(rate) * 100 <= rate as usize);
    }
}

#[test]
fn gain_ramp_is_bounded_monotonic_and_lands_exactly_on_target() {
    let host = create(fixture());
    let (shared, ret) = (dc(FRAMES, 0.8), dc(FRAMES, 0.4));
    let mut feed = Feed::new(&host);
    assert_eq!(feed.block(FRAMES, [None, Some(&ret), Some(&shared)]), MX_OK);
    let record = output(&host, 1);
    assert_eq!(output(&host, 0), vec![0.8; FRAMES * 2]);

    let (result, sequence, _) = control(&host, send("shared", "call", 0.5, false));
    assert_eq!((result, sequence), (MX_OK, 1));
    assert_eq!(
        applied(&host),
        (0, 0),
        "not applied before the audio thread ran"
    );
    let start = feed.frame;
    let mut left = Vec::new();
    for block in 0..6 {
        assert_eq!(feed.block(FRAMES, [None, Some(&ret), Some(&shared)]), MX_OK);
        if block == 0 {
            assert_eq!(applied(&host), (1, start));
        }
        let samples = output(&host, 0);
        for frame in samples.chunks(2) {
            assert!(frame[0].is_finite() && frame[0] == frame[1]);
            left.push(frame[0]);
        }
        assert_eq!(output(&host, 1), record, "other mixes are untouched");
    }
    let target = 0.8 * 0.5;
    assert!(left[0] < 0.8, "ramp starts in the adopting block");
    assert!(left[RAMP / 2] > target, "a ramp, not a step");
    for pair in left.windows(2) {
        assert!(pair[1] <= pair[0], "monotonic");
    }
    for (frame, value) in left.iter().enumerate() {
        assert!(*value >= target);
        if frame + 1 >= RAMP {
            assert_eq!(value.to_bits(), target.to_bits(), "frame {frame}");
        }
    }
}

#[test]
fn mute_reaches_exact_zero_and_unmute_restores_exact_target() {
    let host = create(fixture());
    let (shared, ret) = (dc(FRAMES, 0.8), dc(FRAMES, 0.4));
    let mut feed = Feed::new(&host);
    // The ramp ends inside block RAMP / FRAMES; the block after is all target.
    let settle = |feed: &mut Feed| {
        for _ in 0..RAMP.div_ceil(FRAMES) + 1 {
            assert_eq!(feed.block(FRAMES, [None, Some(&ret), Some(&shared)]), MX_OK);
        }
    };
    settle(&mut feed);
    let (call, record) = (output(&host, 0), output(&host, 1));
    let zeros = vec![0.0f64; FRAMES * 2];
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();

    for request in [
        send("shared", "call", 1.0, true),
        json!({"mixes":[{"mix":"call","gain":1.0,"mute":true}]}),
        json!({"outputs":[{"output":"call-input","gain":1.0,"mute":true}]}),
    ] {
        assert_eq!(control(&host, request.clone()).0, MX_OK);
        settle(&mut feed);
        assert_eq!(
            bits(&output(&host, 0)),
            bits(&zeros),
            "exact +0.0 after {request}"
        );
        assert_eq!(bits(&output(&host, 1)), bits(&record));
        let mut unmute = request;
        let entry = unmute.as_object_mut().unwrap().values_mut().next().unwrap();
        entry[0]["mute"] = json!(false);
        assert_eq!(control(&host, unmute).0, MX_OK);
        settle(&mut feed);
        assert_eq!(
            bits(&output(&host, 0)),
            bits(&call),
            "exact target restored"
        );
    }
    // A muted send keeps its gain: unmute ramps back to it, not to 1.0.
    assert_eq!(control(&host, send("shared", "call", 0.25, true)).0, MX_OK);
    settle(&mut feed);
    assert_eq!(bits(&output(&host, 0)), bits(&zeros));
    assert_eq!(control(&host, send("shared", "call", 0.25, false)).0, MX_OK);
    settle(&mut feed);
    assert_eq!(output(&host, 0), vec![0.8 * 0.25; FRAMES * 2]);
}

#[test]
fn settled_live_levels_equal_a_fresh_admission_of_the_same_config() {
    let host = create(fixture());
    let (shared, ret) = (dc(FRAMES, 0.7), dc(FRAMES, 0.3));
    let mut feed = Feed::new(&host);
    let change = json!({
        "sends":[{"source":"return","mix":"record","gain":0.1,"mute":false},
                 {"source":"shared","mix":"call","gain":0.6,"mute":false}],
        "mixes":[{"mix":"record","gain":0.8,"mute":false}],
        "outputs":[{"output":"record-input","gain":0.9,"mute":false}]
    });
    assert_eq!(control(&host, change).0, MX_OK);
    for _ in 0..RAMP.div_ceil(FRAMES) + 1 {
        assert_eq!(feed.block(FRAMES, [None, Some(&ret), Some(&shared)]), MX_OK);
    }
    let mut value = fixture();
    value["config"]["sends"][0]["gain"] = json!(0.6);
    value["config"]["sends"][2]["gain"] = json!(0.1);
    value["config"]["mixes"][1]["master"] = json!({"gain":0.8,"mute":false});
    value["config"]["outputs"][1]["gain"] = json!(0.9);
    let fresh = create(value);
    assert_eq!(
        Feed::new(&fresh).block(FRAMES, [None, Some(&ret), Some(&shared)]),
        MX_OK
    );
    for index in 0..2 {
        let (live, admitted) = (output(&host, index), output(&fresh, index));
        assert!(live
            .iter()
            .zip(&admitted)
            .all(|(a, b)| a.to_bits() == b.to_bits()));
    }
}

#[test]
fn control_rejections_are_atomic_and_leave_levels_unchanged() {
    let host = create(fixture());
    for (request, code) in [
        (send("shared", "call", 1.5, false), MX_POLICY),
        (send("shared", "call", -0.1, false), MX_POLICY),
        // record: shared 0.5 + return 0.6 > headroom 1.
        (send("return", "record", 0.6, false), MX_POLICY),
        (
            json!({"mixes":[{"mix":"record","gain":2.0,"mute":false}]}),
            MX_POLICY,
        ),
        (send("private", "call", 0.5, false), MX_INVALID), // no such send: never created live
        (send("return", "call", 0.5, false), MX_INVALID),
        (
            json!({"mixes":[{"mix":"nope","gain":1.0,"mute":false}]}),
            MX_INVALID,
        ),
        (
            json!({"outputs":[{"output":"nope","gain":1.0,"mute":false}]}),
            MX_INVALID,
        ),
        (
            json!({"sends":[{"source":"shared","mix":"call","gain":1.0}]}),
            MX_INVALID,
        ),
        (json!({"sends":[],"extra":1}), MX_INVALID),
        (json!({}), MX_INVALID),
        (
            json!({"sends":[{"source":"shared","mix":"call","gain":0.1,"mute":false},
                            {"source":"shared","mix":"call","gain":0.2,"mute":false}]}),
            MX_INVALID,
        ),
        // A valid change in the same batch as an invalid one is not applied.
        (
            json!({"sends":[{"source":"shared","mix":"call","gain":0.1,"mute":false}],
                   "outputs":[{"output":"call-input","gain":7.0,"mute":false}]}),
            MX_POLICY,
        ),
    ] {
        let (result, sequence, error) = control(&host, request.clone());
        assert_eq!(result, code, "{request}: {error}");
        assert_eq!(sequence, 0);
        assert!(!error.is_empty());
    }
    for text in [
        &b"{\"sends\":[{\"source\":\"shared\",\"mix\":\"call\",\"gain\":1e999,\"mute\":false}]}"[..],
        b"\xff",
        b"nan",
    ] {
        assert_eq!(control_bytes(&host, text).0, MX_INVALID);
    }
    let mut sequence = 5;
    assert_eq!(
        unsafe { mx_host_control_v1(host.0, ptr::null(), 0, &mut sequence, ptr::null_mut(), 0) },
        MX_INVALID
    );
    assert_eq!(sequence, 0);
    let bytes = b"{}";
    assert_eq!(
        unsafe {
            mx_host_control_v1(
                ptr::null_mut(),
                bytes.as_ptr(),
                2,
                &mut sequence,
                ptr::null_mut(),
                0,
            )
        },
        MX_INVALID
    );
    assert_eq!(
        unsafe {
            mx_host_control_v1(
                host.0,
                bytes.as_ptr(),
                2,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            )
        },
        MX_INVALID
    );

    // Nothing above changed the graph.
    let data = blocks();
    assert_eq!(run(&host, 0, &inputs(&data, stamp(0))), MX_OK);
    assert_eq!(output(&host, 0), [0.4, -0.4, 0.8, -0.8]);
    assert_eq!(applied(&host), (0, 0));
    // Raising return alone breaks headroom; moving both sends together does not.
    let swap = json!({"sends":[{"source":"shared","mix":"record","gain":0.3,"mute":false},
                               {"source":"return","mix":"record","gain":0.7,"mute":false}]});
    assert_eq!(control(&host, swap).0, MX_OK);
}

#[test]
fn applied_sequence_reports_the_newest_snapshot_the_audio_thread_used() {
    let host = create(fixture());
    let shared = dc(FRAMES, 0.5);
    let mut feed = Feed::new(&host);
    assert_eq!(applied(&host), (0, 0));
    let both = [Some(&shared[..]), Some(&shared[..]), Some(&shared[..])];
    assert_eq!(feed.block(FRAMES, both), MX_OK);
    assert_eq!(control(&host, send("shared", "call", 0.9, false)).1, 1);
    assert_eq!(control(&host, send("shared", "call", 0.8, false)).1, 2);
    assert_eq!(feed.block(FRAMES, both), MX_OK);
    assert_eq!(
        applied(&host),
        (2, FRAMES as u64),
        "latest snapshot wins, with its first frame"
    );
    assert_eq!(feed.block(FRAMES, both), MX_OK);
    assert_eq!(applied(&host), (2, FRAMES as u64));
    assert_eq!(control(&host, send("shared", "call", 0.7, false)).1, 3);
    assert_eq!(feed.block(FRAMES, both), MX_OK);
    assert_eq!(applied(&host), (3, 3 * FRAMES as u64));
    // A block that adopts a snapshot and then fails never reports it; a
    // revoked host refuses control. The wrong encoding fails after adoption.
    assert_eq!(control(&host, send("shared", "call", 0.6, false)).1, 4);
    let s = feed.stamp();
    let mut input: [MxInput; 3] = std::array::from_fn(|_| MxInput {
        bytes: shared.as_ptr(),
        byte_count: shared.len(),
        encoding: 2,
        sample_rate_hz: 48_000,
        channels: 2,
        stamp: s,
    });
    input[2].encoding = 1;
    assert_eq!(
        unsafe { mx_host_process(host.0, s.captured_ns, s, FRAMES, input.as_ptr(), 3) },
        MX_FORMAT
    );
    assert_eq!(applied(&host), (3, 3 * FRAMES as u64));
    assert_eq!(
        control(&host, send("shared", "call", 0.5, false)).0,
        MX_INACTIVE
    );
    let (mut s, mut f) = (0, 0);
    assert_eq!(
        unsafe { mx_host_control_applied_v1(ptr::null(), &mut s, &mut f) },
        MX_INVALID
    );
    assert_eq!(
        unsafe { mx_host_control_applied_v1(host.0, ptr::null_mut(), &mut f) },
        MX_INVALID
    );
    let revoked = create(fixture());
    unsafe { mx_host_revoke(revoked.0) };
    assert_eq!(
        control(&revoked, send("shared", "call", 0.5, false)).0,
        MX_INACTIVE
    );
}

struct Shared(*mut MxHost);
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

#[test]
fn concurrent_control_never_tears_output_or_allocates_on_the_audio_thread() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    let host = create(fixture());
    let pointer = Arc::new(Shared(host.0));
    let stop = Arc::new(AtomicBool::new(false));
    let last = Arc::new(AtomicU64::new(0));
    let writer = {
        let (pointer, stop, last) = (pointer.clone(), stop.clone(), last.clone());
        std::thread::spawn(move || {
            let mut calls = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let k = calls % 7;
                let g = |n: u64| (n % 5) as f64 / 4.0;
                let a = g(calls / 7);
                let request = json!({
                    "sends":[{"source":"shared","mix":"call","gain":g(calls),"mute":k == 3},
                             {"source":"shared","mix":"record","gain":a * 0.5,"mute":false},
                             {"source":"return","mix":"record","gain":1.0 - a * 0.5,"mute":k == 5}],
                    "mixes":[{"mix":"record","gain":g(calls + 2),"mute":k == 1}],
                    "outputs":[{"output":"call-input","gain":g(calls + 1),"mute":k == 6}]
                });
                let bytes = serde_json::to_vec(&request).unwrap();
                let mut sequence = 0;
                let result = unsafe {
                    mx_host_control_v1(
                        pointer.0,
                        bytes.as_ptr(),
                        bytes.len(),
                        &mut sequence,
                        ptr::null_mut(),
                        0,
                    )
                };
                assert_eq!(result, MX_OK, "{request}");
                last.store(sequence, Ordering::Relaxed);
                calls += 1;
            }
            calls
        })
    };
    let (full, neg) = (dc(FRAMES, 0.9), dc(FRAMES, -0.9));
    let mut feed = Feed::new(&host);
    let mut seen = 0;
    HEAP.with(|n| n.set(Some(0)));
    for block in 0..3000 {
        let source = if block % 2 == 0 { &full } else { &neg };
        assert_eq!(
            feed.block(FRAMES, [Some(source), Some(source), Some(source)]),
            MX_OK
        );
        // Every published batch keeps record's sends summing to <= 1, so a
        // torn or mixed snapshot (e.g. shared 0.5 from one batch with return
        // 1.0 from another) would exceed record's bound of 0.9 * 0.5.
        for (index, bound) in [(0, 0.9), (1, 0.45)] {
            let mut p = ptr::null();
            let mut count = 0;
            assert_eq!(
                unsafe { mx_host_output(host.0, index, &mut p, &mut count) },
                MX_OK
            );
            for sample in unsafe { slice::from_raw_parts(p, count) } {
                assert!(
                    sample.is_finite() && sample.abs() <= bound + 1e-12,
                    "{index}: {sample}"
                );
            }
        }
        let (mut sequence, mut frame) = (0, 0);
        unsafe { mx_host_control_applied_v1(host.0, &mut sequence, &mut frame) };
        assert!(sequence >= seen && frame < feed.frame);
        seen = sequence;
    }
    let operations = HEAP.with(|n| n.replace(None).unwrap());
    stop.store(true, Ordering::Relaxed);
    let calls = writer.join().unwrap();
    assert_eq!(
        operations, 0,
        "the audio thread never allocates, even while control does"
    );
    assert!(calls > 10 && seen > 0, "calls {calls}, applied {seen}");
    assert!(seen <= last.load(Ordering::Relaxed));
}

fn silence_mode() -> Owned {
    let mut value = fixture();
    value["missingInput"] = json!("silence");
    create(value)
}

#[test]
fn silence_mode_treats_missing_input_as_one_silent_cycle_and_resumes() {
    let host = silence_mode();
    let (shared, ret, private) = (dc(FRAMES, 0.8), dc(FRAMES, 0.4), dc(FRAMES, 0.9));
    let reference = create(fixture());
    let mut expected = Feed::new(&reference);
    assert_eq!(
        expected.block(FRAMES, [Some(&private), Some(&ret), Some(&shared)]),
        MX_OK
    );
    let (call, record) = (output(&reference, 0), output(&reference, 1));
    let only_return = vec![0.4 * 0.25 * 0.5; FRAMES * 2];
    let mut feed = Feed::new(&host);
    // Link setup: no buffers at all for several cycles, then a gap mid-stream.
    for (cycles, present) in [(5, false), (5, true), (10, false), (5, true)] {
        for _ in 0..cycles {
            HEAP.with(|n| n.set(Some(0)));
            let result = if present {
                feed.block(FRAMES, [Some(&private), Some(&ret), Some(&shared)])
            } else {
                feed.block(FRAMES, [None, Some(&ret), None])
            };
            assert_eq!(HEAP.with(|n| n.replace(None).unwrap()), 0);
            assert_eq!(result, MX_OK);
            if present {
                assert_eq!(output(&host, 0), call);
                assert_eq!(output(&host, 1), record);
            } else {
                assert_eq!(output(&host, 0), vec![0.0; FRAMES * 2]);
                assert_eq!(output(&host, 1), only_return);
            }
        }
    }
    // Every source can be missing at once.
    assert_eq!(feed.block(FRAMES, [None, None, None]), MX_OK);
    assert_eq!(output(&host, 1), vec![0.0; FRAMES * 2]);
    assert_eq!(
        feed.block(FRAMES, [Some(&private), Some(&ret), Some(&shared)]),
        MX_OK
    );
    assert_eq!(output(&host, 0), call);
}

#[test]
fn silence_mode_keeps_invalid_input_and_authority_terminal() {
    let shared = dc(FRAMES, 0.8);
    for mode in 0..7 {
        let host = silence_mode();
        let mut feed = Feed::new(&host);
        assert_eq!(feed.block(FRAMES, [None, None, Some(&shared)]), MX_OK);
        let s = feed.stamp();
        let mut input: [MxInput; 3] = std::array::from_fn(|_| MxInput {
            bytes: ptr::null(),
            byte_count: 0,
            encoding: 0,
            sample_rate_hz: 0,
            channels: 0,
            stamp: s,
        });
        input[2] = MxInput {
            bytes: shared.as_ptr(),
            byte_count: shared.len(),
            encoding: 2,
            sample_rate_hz: 48_000,
            channels: 2,
            stamp: s,
        };
        let nan = dc(FRAMES, f64::NAN);
        let (mut engine, mut frames) = (s, FRAMES);
        let expected = match mode {
            0 => {
                input[2].encoding = 1;
                MX_FORMAT
            }
            1 => {
                input[2].byte_count -= 8;
                MX_SAMPLES
            }
            2 => {
                // NULL with a length is not "missing".
                input[0] = input[2];
                input[0].bytes = ptr::null();
                MX_SAMPLES
            }
            3 => {
                input[2].bytes = nan.as_ptr();
                MX_SAMPLES
            }
            4 => {
                input[2].stamp.generation += 1;
                MX_STALE
            }
            5 => {
                engine.revision += 1;
                MX_STALE
            }
            _ => {
                frames = FRAMES + 1;
                MX_SAMPLES
            }
        };
        assert_eq!(
            unsafe {
                mx_host_process(
                    host.0,
                    engine.captured_ns,
                    engine,
                    frames,
                    input.as_ptr(),
                    3,
                )
            },
            expected,
            "mode {mode}"
        );
        inactive(&host, 0);
        assert_eq!(
            control(&host, send("shared", "call", 0.5, false)).0,
            MX_INACTIVE
        );
    }
    let mut value = fixture();
    value["missingInput"] = json!("drop");
    rejected(value);
}

#[test]
fn silence_mode_resumes_a_source_whose_stamps_trail_the_engine() {
    // Source capture times may trail the engine's by more than one block
    // (here 120 us against 50 us blocks); a silent gap must not turn the
    // next real buffer into a time regression.
    const LAG: u64 = 120_000;
    let host = silence_mode();
    let shared = dc(FRAMES, 0.8);
    let mut feed = Feed::new(&host);
    for present in [true, true, true, false, false, true, true, false, true] {
        let s = feed.stamp();
        let missing = MxInput {
            bytes: ptr::null(),
            byte_count: 0,
            encoding: 0,
            sample_rate_hz: 0,
            channels: 0,
            stamp: MxStamp::default(),
        };
        let mut input = [missing; 3];
        if present {
            input[2] = MxInput {
                bytes: shared.as_ptr(),
                byte_count: shared.len(),
                encoding: 2,
                sample_rate_hz: 48_000,
                channels: 2,
                stamp: MxStamp {
                    captured_ns: s.captured_ns.saturating_sub(LAG),
                    ..s
                },
            };
        }
        assert_eq!(
            unsafe { mx_host_process(host.0, s.captured_ns, s, FRAMES, input.as_ptr(), 3) },
            MX_OK,
            "sequence {}",
            s.sequence
        );
        feed.sequence += 1;
        feed.frame += FRAMES as u64;
        let expected = if present { 0.8 } else { 0.0 };
        assert_eq!(output(&host, 0), vec![expected; FRAMES * 2]);
    }
}

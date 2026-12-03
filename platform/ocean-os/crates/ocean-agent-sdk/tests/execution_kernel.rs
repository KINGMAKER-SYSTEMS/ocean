use ocean_agent_sdk::execution_kernel::{
    CallbackRequest, CellGate, CellOutput, CellStatus, FrameError, HostMessage, KernelChannel,
    KernelMessage, Language, Refusal, MAX_CALLBACKS_PER_CELL, MAX_CELL_OUTPUT_BYTES,
    MAX_FRAME_BYTES,
};
use serde_json::{json, Map, Value};
use uuid::Uuid;

const HOST: &str = include_str!("fixtures/execution_kernel/host.ndjson");
const WORKER: &str = include_str!("fixtures/execution_kernel/worker.ndjson");
const PARENT: &str = "plugin__kernel__run";

fn callback() -> CallbackRequest {
    let line = WORKER.split_inclusive('\n').nth(1).unwrap();
    let KernelMessage::Callback(request) = KernelMessage::decode(line.as_bytes()).unwrap() else {
        panic!("expected callback fixture");
    };
    request
}

fn output() -> CellOutput {
    let line = WORKER.split_inclusive('\n').nth(2).unwrap();
    let KernelMessage::Finished(output) = KernelMessage::decode(line.as_bytes()).unwrap() else {
        panic!("expected finished fixture");
    };
    output
}

fn schema(_name: &str, args: &Map<String, Value>) -> bool {
    args.len() == 1 && args.get("path").is_some_and(Value::is_string)
}

#[test]
fn both_languages_share_exact_wire_shapes() {
    for (fixture, from_host) in [(HOST, true), (WORKER, false)] {
        for language in ["python", "javascript"] {
            let fixture = fixture.replace("python", language);
            for line in fixture.split_inclusive('\n') {
                let bytes = line.as_bytes();
                let encoded = if from_host {
                    HostMessage::decode(bytes).unwrap().encode().unwrap()
                } else {
                    KernelMessage::decode(bytes).unwrap().encode().unwrap()
                };
                assert_eq!(encoded, bytes);
            }
        }
    }
}

#[test]
fn wire_rejects_invalid_frames_and_authority_overrides() {
    let reply = HOST.split_inclusive('\n').nth(2).unwrap();
    assert!(HostMessage::decode(
        reply
            .replace(
                r#""status":"denied""#,
                r#""status":"denied","text":"unexpected""#
            )
            .as_bytes()
    )
    .is_err());
    let run = HOST.split_inclusive('\n').nth(1).unwrap();
    for field in ["env", "packages", "cwd", "permission_policy"] {
        let malformed = run.replace(
            r#""source":"value = 42""#,
            &format!(r#""source":"value = 42","{field}":{{}}"#),
        );
        assert!(
            HostMessage::decode(malformed.as_bytes()).is_err(),
            "{field}"
        );
    }
    let raw = WORKER.split_inclusive('\n').nth(1).unwrap();
    for malformed in [
        raw.replace(r#""version":1"#, r#""version":2"#),
        raw.replace("ocean.execution.kernel", "ocean.extension.service"),
        raw.replace(r#""sequence":1"#, r#""sequence":1,"sequence":2"#),
        raw.replace(r#""arguments":{"path":"README.md"}"#, r#""arguments":[]"#),
        raw.replace(
            r#""path":"README.md""#,
            r#""path":"README.md","path":"other""#,
        ),
        raw.replace(r#""sequence":1"#, r#""sequence":1,"approval":"allow""#),
        raw.replace(r#""type":"callback""#, r#""type":"install""#),
        raw.trim_end().to_owned(),
    ] {
        assert!(
            KernelMessage::decode(malformed.as_bytes()).is_err(),
            "{malformed}"
        );
    }
}

#[test]
fn wire_refuses_serde_alternate_object_and_string_representations() {
    let raw = WORKER.split_inclusive('\n').nth(1).unwrap();
    let frame: Value = serde_json::from_str(raw).unwrap();
    let message = &frame["message"];
    let scope = &message["scope"];
    let kernel = &scope["kernel"];
    for (pointer, invalid) in [
        ("/protocol", json!({"ocean.execution.kernel": null})),
        ("/message/type", json!(1)),
        (
            "/message",
            json!(["callback", scope, 1, "read", {"path": "README.md"}]),
        ),
        (
            "/message/scope",
            json!([kernel, scope["turn_id"], scope["cell_id"]]),
        ),
        (
            "/message/scope/kernel",
            json!([kernel["session_id"], kernel["kernel_id"], "python"]),
        ),
        ("/message/scope/kernel/language", json!({"python": null})),
    ] {
        let mut malformed = frame.clone();
        *malformed.pointer_mut(pointer).unwrap() = invalid;
        let bytes = format!("{malformed}\n");
        assert!(
            KernelMessage::decode(bytes.as_bytes()).is_err(),
            "{pointer}"
        );
    }

    let raw = WORKER.split_inclusive('\n').nth(2).unwrap();
    assert!(KernelMessage::decode(
        raw.replace(r#""status":"completed""#, r#""status":{"completed":null}"#)
            .as_bytes()
    )
    .is_err());
    let raw = HOST.split_inclusive('\n').nth(2).unwrap();
    for invalid in [r#"["denied"]"#, r#"{"status":1}"#] {
        assert!(
            HostMessage::decode(raw.replace(r#"{"status":"denied"}"#, invalid).as_bytes()).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn identical_envelope_on_another_channel_or_with_a_changed_scope_is_refused() {
    let channel = KernelChannel::default();
    let stranger = KernelChannel::default();
    let mut request = callback();
    let scope = request.scope;
    let mut gate = CellGate::new(&channel, scope, PARENT, &["read"]);
    assert_eq!(
        gate.accept_callback(&stranger, &request, |_, _| panic!(
            "must reject before schema"
        )),
        Err(Refusal::WrongOrigin)
    );
    for different_scope in [
        {
            let mut s = scope;
            s.kernel.session_id = Uuid::new_v4().into();
            s
        },
        {
            let mut s = scope;
            s.kernel.kernel_id = Uuid::new_v4();
            s
        },
        {
            let mut s = scope;
            s.kernel.language = Language::JavaScript;
            s
        },
        {
            let mut s = scope;
            s.turn_id = Uuid::new_v4().into();
            s
        },
        {
            let mut s = scope;
            s.cell_id = Uuid::new_v4();
            s
        },
    ] {
        request.scope = different_scope;
        assert_eq!(
            gate.accept_callback(&channel, &request, |_, _| panic!(
                "must reject before schema"
            )),
            Err(Refusal::WrongOrigin)
        );
    }
    request.scope = scope;
    assert_eq!(gate.accept_callback(&channel, &request, schema), Ok(()));
}

#[test]
fn only_reviewed_leaf_calls_with_valid_arguments_can_reach_permission_dispatch() {
    let channel = KernelChannel::default();
    let mut request = callback();
    let mut gate = CellGate::new(&channel, request.scope, PARENT, &["read", PARENT]);
    for (target, refusal) in [
        (PARENT, Refusal::RecursiveTool),
        ("plugin__other_kernel__run", Refusal::ToolNotAllowed),
        ("bash", Refusal::ToolNotAllowed),
        ("read_alias", Refusal::ToolNotAllowed),
    ] {
        request.tool = target.into();
        assert_eq!(
            gate.accept_callback(&channel, &request, |_, _| panic!(
                "must reject before schema"
            )),
            Err(refusal)
        );
    }
    request.tool = "read".into();
    request.arguments.insert("path".into(), json!(12));
    assert_eq!(
        gate.accept_callback(&channel, &request, schema),
        Err(Refusal::InvalidArguments)
    );
    assert_eq!(gate.accept_callback(&channel, &callback(), schema), Ok(()));
}

#[test]
fn callbacks_are_serial_single_use_and_bounded() {
    let channel = KernelChannel::default();
    let mut request = callback();
    let scope = request.scope;
    let mut gate = CellGate::new(&channel, scope, PARENT, &["read"]);
    assert_eq!(
        gate.complete_callback(&channel, scope, 1),
        Err(Refusal::CallbackOrder)
    );
    for sequence in 1..=MAX_CALLBACKS_PER_CELL {
        request.sequence = sequence;
        assert_eq!(gate.accept_callback(&channel, &request, schema), Ok(()));
        request.sequence += 1;
        assert_eq!(
            gate.accept_callback(&channel, &request, schema),
            Err(Refusal::CallbackOrder)
        );
        assert_eq!(
            gate.complete_callback(&channel, scope, sequence + 1),
            Err(Refusal::CallbackOrder)
        );
        assert_eq!(
            gate.finish(&channel, &output()),
            Err(Refusal::CallbackOrder)
        );
        assert_eq!(gate.complete_callback(&channel, scope, sequence), Ok(()));
        request.sequence = sequence;
        assert_eq!(
            gate.accept_callback(&channel, &request, schema),
            Err(Refusal::CallbackOrder)
        );
    }
    request.sequence = MAX_CALLBACKS_PER_CELL + 1;
    assert_eq!(
        gate.accept_callback(&channel, &request, schema),
        Err(Refusal::CallbackLimit)
    );
    assert_eq!(gate.finish(&channel, &output()), Ok(()));
    assert_eq!(gate.finish(&channel, &output()), Err(Refusal::Closed));
}

#[test]
fn revocation_blocks_new_callbacks_and_discards_late_completions() {
    let channel = KernelChannel::default();
    let request = callback();
    let mut gate = CellGate::new(&channel, request.scope, PARENT, &["read"]);
    assert_eq!(gate.accept_callback(&channel, &request, schema), Ok(()));
    gate.revoke();
    assert_eq!(
        gate.complete_callback(&channel, request.scope, 1),
        Err(Refusal::Closed)
    );
    assert_eq!(gate.finish(&channel, &output()), Err(Refusal::Closed));
    assert_eq!(
        gate.accept_callback(&channel, &request, schema),
        Err(Refusal::Closed)
    );

    let mut next = callback();
    next.scope.cell_id = Uuid::new_v4();
    let mut gate = CellGate::new(&channel, next.scope, PARENT, &["read"]);
    assert_eq!(gate.accept_callback(&channel, &next, schema), Ok(()));
    assert_eq!(
        gate.complete_callback(&channel, request.scope, 1),
        Err(Refusal::WrongOrigin)
    );
    assert_eq!(gate.complete_callback(&channel, next.scope, 1), Ok(()));
}

#[test]
fn output_budget_counts_utf8_across_fields_and_checks_encoded_size() {
    let channel = KernelChannel::default();
    let mut output = output();
    output.stdout = "é".repeat((MAX_CELL_OUTPUT_BYTES - 4) / 2);
    output.stderr = "ab".into();
    output.result = "42".into();
    let mut gate = CellGate::new(&channel, output.scope, PARENT, &[]);
    assert_eq!(gate.finish(&channel, &output), Ok(()));

    output.stderr.push('!');
    let encoded = KernelMessage::Finished(output).encode().unwrap();
    let KernelMessage::Finished(mut output) = KernelMessage::decode(&encoded).unwrap() else {
        panic!("expected terminal output");
    };
    let mut gate = CellGate::new(&channel, output.scope, PARENT, &[]);
    assert_eq!(gate.finish(&channel, &output), Err(Refusal::OutputLimit));
    assert_eq!(gate.finish(&channel, &output), Err(Refusal::Closed));

    output.stdout = "\n".repeat(MAX_CELL_OUTPUT_BYTES - 5);
    assert!(matches!(
        KernelMessage::Finished(output).encode(),
        Err(FrameError::TooLarge { .. })
    ));
    assert!(matches!(
        KernelMessage::decode(&vec![b'x'; MAX_FRAME_BYTES + 1]),
        Err(FrameError::TooLarge { .. })
    ));
}

#[test]
fn worker_reported_overflow_is_terminal_without_requiring_a_large_frame() {
    let channel = KernelChannel::default();
    let scope = output().scope;
    let overflow = KernelMessage::Finished(CellOutput {
        scope,
        status: CellStatus::OutputLimit,
        stdout: String::new(),
        stderr: String::new(),
        result: String::new(),
    });
    let bytes = overflow.encode().unwrap();
    let KernelMessage::Finished(overflow) = KernelMessage::decode(&bytes).unwrap() else {
        panic!("expected terminal output");
    };
    let mut gate = CellGate::new(&channel, scope, PARENT, &[]);
    assert_eq!(gate.finish(&channel, &overflow), Err(Refusal::OutputLimit));
    assert_eq!(gate.finish(&channel, &output()), Err(Refusal::Closed));
}

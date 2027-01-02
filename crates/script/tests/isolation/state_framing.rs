use super::worker;
use openape_script::abi::limits;
use openape_script::protocol::{self, Request, Response, request, response};
use openape_script::{
    BatchIn, Code, Engine, LoadOptions, StateEntry, StateSnapshot, StateValue, wire,
};

const MAX_STATE_WIRE_BYTES: usize = 8 + limits::STATE_BYTES + 9 * limits::STATE_ENTRIES;

fn full_state() -> StateSnapshot {
    StateSnapshot {
        version: 0,
        entries: (0..limits::STATE_ENTRIES)
            .map(|index| StateEntry {
                key: format!("{index:064}"),
                value: StateValue::Text("x".repeat(192)),
            })
            .collect(),
    }
}

fn step_payload(state: &[u8], batch: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.push(request::STEP);
    bytes.extend_from_slice(
        &u32::try_from(state.len())
            .expect("状态长度不超过 u32")
            .to_le_bytes(),
    );
    bytes.extend_from_slice(state);
    bytes.extend_from_slice(
        &u32::try_from(batch.len())
            .expect("批长度不超过 u32")
            .to_le_bytes(),
    );
    bytes.extend_from_slice(batch);
    bytes
}

fn inited_payload(state: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.push(response::INITED);
    bytes.extend_from_slice(
        &u32::try_from(state.len())
            .expect("状态长度不超过 u32")
            .to_le_bytes(),
    );
    bytes.extend_from_slice(state);
    bytes
}

#[test]
fn state_protocol_accepts_max_encoded_snapshot_and_rejects_next_byte() {
    let encoded_state = wire::encode_state(&full_state()).expect("编码满额状态");
    assert_eq!(encoded_state.len(), MAX_STATE_WIRE_BYTES);

    let request = Request::Step {
        state: encoded_state.clone(),
        batch: Vec::new(),
    };
    let encoded = protocol::encode_request(&request).expect("编码 Step");
    assert_eq!(
        protocol::decode_request(&encoded).expect("解码 Step"),
        request
    );

    let response = Response::Inited {
        state: encoded_state,
    };
    let encoded = protocol::encode_response(&response).expect("编码 Inited");
    assert_eq!(
        protocol::decode_response(&encoded).expect("解码 Inited"),
        response
    );

    let oversized = vec![0; MAX_STATE_WIRE_BYTES + 1];
    assert_eq!(
        protocol::encode_request(&Request::Step {
            state: oversized.clone(),
            batch: Vec::new(),
        })
        .expect_err("Step 多一字节")
        .code(),
        Code::OutOfRange
    );
    assert_eq!(
        protocol::encode_response(&Response::Inited {
            state: oversized.clone(),
        })
        .expect_err("Inited 多一字节")
        .code(),
        Code::OutOfRange
    );
    assert_eq!(
        protocol::decode_request(&step_payload(&oversized, &[]))
            .expect_err("Step 解码多一字节")
            .code(),
        Code::OutOfRange
    );
    assert_eq!(
        protocol::decode_response(&inited_payload(&oversized))
            .expect_err("Inited 解码多一字节")
            .code(),
        Code::OutOfRange
    );
}

#[test]
fn full_payload_survives_worker_init_and_step_framing() {
    let mut engine = worker(5000);
    let artifact = engine
        .load(
            "function init() local state={} for i=1,256 do state[string.format('%064d',i)]=string.rep('x',192) end return state end\nfunction step(state,batch) return {},{} end",
            &LoadOptions::default(),
        )
        .expect("编译");
    let state = engine
        .init(&artifact, &super::init_config())
        .expect("满额状态");
    assert_eq!(state.entries.len(), limits::STATE_ENTRIES);
    assert_eq!(
        wire::encode_state(&state).expect("编码").len(),
        MAX_STATE_WIRE_BYTES
    );
    let output = engine
        .step(&artifact, &state, &BatchIn::empty(1, 0, 1, 1))
        .expect("满额输入");
    assert_eq!(output.state, state.entries);

    let mut over = state;
    if let Some(StateEntry {
        value: StateValue::Text(text),
        ..
    }) = over.entries.first_mut()
    {
        text.push('x');
    }
    assert_eq!(
        wire::encode_state(&over).expect_err("净额多一字节").code(),
        Code::StateTooLarge
    );
}

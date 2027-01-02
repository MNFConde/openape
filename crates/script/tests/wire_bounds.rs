//! 工作进程帧与三种批输入的公开编解码契约。
#![allow(clippy::expect_used)]
use openape_script::{abi::limits, *};
#[test]
fn framed_messages_keep_incomplete_prefix_and_consume_exactly_one() {
    let mut buf = vec![0; 4];
    assert_eq!(wire::take_frame(&mut buf).expect("空帧"), Some(vec![]));
    assert!(buf.is_empty(), "空帧应消费完整长度前缀");
    let payload = vec![42; 258];
    let full = wire::frame(&payload);
    assert_eq!(&full[..4], &[2, 1, 0, 0]);
    for n in [0, 1, 2, 3, 4, 261] {
        let mut b = full[..n].to_vec();
        assert!(wire::take_frame(&mut b).expect("等待后续").is_none());
        assert_eq!(b, full[..n]);
        b.extend_from_slice(&full[n..]);
        b.extend_from_slice(&[1, 0, 0, 0, 9]);
        assert_eq!(
            wire::take_frame(&mut b).expect("解析"),
            Some(payload.clone())
        );
        assert_eq!(b, [1, 0, 0, 0, 9]);
    }
    let mut max = (limits::WIRE_MESSAGE_BYTES as u32).to_le_bytes().to_vec();
    assert!(wire::take_frame(&mut max).expect("最大合法声明").is_none());
    max[0] = 1;
    assert_eq!(
        wire::take_frame(&mut max).expect_err("过长").code(),
        Code::OutOfRange
    );
}
#[test]
fn full_mixed_batch_keeps_extended_frames_dtos_and_signed_signal_values() {
    let mut b = BatchIn::empty(17, 2, 4, 99);
    b.frames = vec![
        RawFrameIn {
            id: 0x12345,
            extended: true,
            data: vec![42; 64]
        };
        512
    ];
    b.dtos = (0..256)
        .map(|odt| DtoIn {
            odt,
            data: vec![9; 64],
        })
        .collect();
    b.signals = (0..4096)
        .map(|i| SignalIn {
            key: format!("s{i}"),
            raw: -i,
            physical: 1.25,
        })
        .collect();
    let encoded = wire::encode_batch(&b).expect("混合批");
    assert_eq!(wire::decode_batch(&encoded).expect("解码"), b);
    let mut bad = encoded;
    assert_eq!(bad[48], 1, "首帧 extended 标志位于 offset 48");
    bad[48] = 2;
    assert_eq!(
        wire::decode_batch(&bad).expect_err("非法布尔").code(),
        Code::OutOfRange
    );
    for i in 0..3 {
        let mut over = b.clone();
        match i {
            0 => over.frames.push(b.frames[0].clone()),
            1 => over.dtos.push(b.dtos[0].clone()),
            _ => over.signals.push(b.signals[0].clone()),
        }
        let error = wire::encode_batch(&over)
            .and_then(|v| wire::decode_batch(&v))
            .expect_err("越界");
        assert_eq!(error.code(), Code::OutOfRange);
    }
}
#[test]
fn vector_verifier_checks_sequence_format_and_tolerance() {
    use vectors::{VECTOR_SCRIPT, verify_script};
    for case in vectors::cases()
        .into_iter()
        .filter(|c| c.expect_error.is_some())
    {
        assert_eq!(case.expected_intents, 0);
    }
    let full = format!(
        r#"{VECTOR_SCRIPT}
local initialize,run=init,step
local seq=0
function init(c)
 assert(c.fields==0 and c.generation==0)
 return initialize(c)
end
function step(s,b)
 seq=seq+1
 assert(b.epoch==1 and b.generation==0 and b.batch_no==seq)
 for _,f in ipairs(b.frames) do assert(f.extended==false) end
 local values,intents=run(s,b)
 for _,v in ipairs(values) do if v.key=="timeout" and v.physical==0 then v.physical=1e-9 end end
 return values,intents
end"#
    );
    let report = verify_script(&full).expect("参照");
    assert!(report.is_ok(), "{report:?}");
    let wrong = verify_script(&full.replace("1e-9", "2e-9")).expect("超容差");
    assert!(
        wrong
            .divergences
            .iter()
            .any(|d| d.detail.contains("timeout"))
    );
    let renamed =
        verify_script(&full.replace("v.physical=1e-9", "v.key='unknown'")).expect("键变化");
    assert!(!renamed.is_ok());
}

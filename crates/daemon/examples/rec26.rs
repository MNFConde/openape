//! 固定机配对测试的独立录制进程。首个采样后报告 READY，标准输入触发收尾。
use openape_cal_core::{ByteLen, ByteOrder, ElemType};
use openape_proto::{StreamRequest, recording_client::RecordingClient};
use openape_session::{DaqSample, Recorder, RecorderChannel, RecorderConfig};
use openape_xcp::DaqLayout;
use std::path::PathBuf;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut client = RecordingClient::connect(args.next().ok_or("缺少服务地址")?).await?;
    let mf4 = PathBuf::from(args.next().ok_or("缺少录制路径")?);
    let mut layout = DaqLayout::default();
    layout.insert_odt(0, &[ByteLen::TWO; 3]);
    let channels = (0..3)
        .map(|i| {
            RecorderChannel::new(
                0,
                i,
                &format!("signal_{i}"),
                ElemType::U16,
                ByteOrder::Little,
            )
        })
        .collect();
    let rec = Recorder::start(
        RecorderConfig {
            channels,
            csv: mf4.with_extension("csv"),
            mf4,
            queue_capacity: 1024,
            notes: vec![],
        },
        &layout,
    )?;
    let mut stream = client.stream_samples(StreamRequest {}).await?.into_inner();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let result = std::io::stdin().read_line(&mut String::new());
        let _ = tx.send(result);
    });
    let mut first = true;
    loop {
        let x = tokio::select! {
            result=&mut rx=>{result??;break},
            message=stream.message()=>message?.ok_or("采样流意外结束")?,
        };
        if x.pid != 0 {
            continue;
        }
        rec.feed_sample(
            &layout,
            &DaqSample {
                pid: 0,
                timestamp_us: x.timestamp_us,
                payload: x.payload,
            },
        );
        if first {
            println!("READY");
            first = false;
        }
    }
    let st = rec.finish()?;
    println!(
        r#"{{"received":{},"written":{},"dropped_backpressure":{},"decode_errors":{}}}"#,
        st.received, st.written, st.dropped_backpressure, st.decode_errors
    );
    assert!(
        st.received > 0
            && st.received == st.written + st.dropped_backpressure
            && st.decode_errors == 0
    );
    Ok(())
}

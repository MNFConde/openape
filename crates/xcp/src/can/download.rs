use super::*;

impl CanXcpMaster {
    pub(super) async fn prepare_download<'a>(
        &'a mut self,
        address: Address,
        len: ByteLen,
        data: &'a [u8],
    ) -> Result<connection::PendingDownload<'a>, Fault> {
        let chunk = self.download_capacity()?;
        let short = data.len() <= self.frame_width().saturating_sub(SHORT_IO_HEADER);
        let first = if short {
            Command::ShortDownload {
                len: data.len() as u8,
                address_extension: 0,
                address: address.get(),
                data: data.to_vec(),
            }
        } else {
            let part = &data[..chunk.min(data.len())];
            Command::Download {
                len: part.len() as u8,
                data: part.to_vec(),
            }
        };
        let frame = self.command_frame(&first)?;
        if !short {
            self.transact(&Command::SetMta {
                address_extension: 0,
                address: address.get(),
            })
            .await?;
        }
        Ok(connection::PendingDownload::new(async move {
            // 首帧与后续 DOWNLOAD 均不能自动重发。一次准入覆盖整项及读回。
            self.transact_frame(first.code() as u8, frame, 0).await?;
            for piece in data.chunks(chunk).skip(1) {
                self.transact(&Command::Download {
                    len: piece.len() as u8,
                    data: piece.to_vec(),
                })
                .await?;
            }
            self.verify(address, len, data).await
        }))
    }

    /// DOWNLOAD 一帧能带几字节：整帧减去命令码与长度字节。
    fn download_capacity(&self) -> Result<usize, Fault> {
        let width = self.frame_width();
        let chunk = width.saturating_sub(2);
        if chunk == 0 {
            return Err(connection::fault(
                seq::CODEC,
                Severity::Error,
                format!("单帧只有 {width} 字节，放不下写入数据"),
            ));
        }
        Ok(chunk)
    }

    /// 写后读回。不一致时指出第一个差异字节的位置——"不一致"三个字不足以
    /// 定位问题，位置才是。
    async fn verify(
        &mut self,
        address: Address,
        len: ByteLen,
        expected: &[u8],
    ) -> Result<(), Fault> {
        let read_back = self.read(address, len).await?;
        if read_back == expected {
            return Ok(());
        }
        let at = (0..expected.len())
            .find(|index| read_back.get(*index) != Some(&expected[*index]))
            .unwrap_or(0);
        let actual = read_back
            .get(at)
            .map_or_else(|| "响应提前结束".to_string(), |byte| format!("{byte:#04x}"));
        Err(connection::fault(
            seq::VERIFY,
            Severity::Error,
            format!(
                "写后读回不一致：{address} 起第 {at} 字节应为 {:#04x}，读回 {actual}",
                expected[at]
            ),
        )
        .with_hint("确认该地址没有被 ECU 镜像或量程裁剪，且资源已解锁"))
    }
}

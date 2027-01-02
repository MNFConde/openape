//! OPENAPE-CHECK 只证明原连接仍双向可用。启动审批不授权调参，
//! 第二次探测须由工作台在独立人工批准调参后发起。
use super::Failure;
use std::{
    io::{self, BufRead, BufReader, ErrorKind, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

const LIMIT: usize = 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "协作连接复核或回执无效")
}

// 每轮限制总等待时间，分段发送也不能无限续期。
fn frame(reader: &mut BufReader<TcpStream>, wait: Duration, limit: usize) -> io::Result<Vec<u8>> {
    let start = Instant::now();
    let mut line = Vec::new();
    loop {
        let left = wait.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        reader.get_ref().set_read_timeout(Some(left))?;
        let data = reader.fill_buf()?;
        if data.is_empty() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let end = data.iter().position(|b| *b == b'\n');
        let count = end.map_or(data.len(), |i| i + 1);
        if line.len() + count > limit {
            return Err(invalid());
        }
        line.extend_from_slice(&data[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(line);
        }
    }
}

pub(super) fn feed_header(stream: TcpStream, wait: Duration) -> io::Result<(TcpStream, Vec<u8>)> {
    let mut reader = BufReader::new(stream);
    let line = frame(&mut reader, wait, 4096)?;
    // 工作台必须等客户端订阅后才能发送事件，不能丢弃提前到达的字节。
    if !reader.buffer().is_empty() {
        return Err(invalid());
    }
    Ok((reader.into_inner(), line))
}

fn nonce(line: &[u8]) -> io::Result<u64> {
    let hex = line
        .strip_prefix(b"OPENAPE-CHECK ")
        .and_then(|bytes| bytes.strip_suffix(b"\n"))
        .ok_or_else(invalid)?;
    if hex.len() != 16 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid());
    }
    u64::from_str_radix(std::str::from_utf8(hex).map_err(|_| invalid())?, 16).map_err(|_| invalid())
}

fn echo(peer: &mut TcpStream, line: &[u8]) -> io::Result<()> {
    // 发现 FIN 或预发的下一帧时，不再返回连接确认。
    peer.set_nonblocking(true)?;
    let pending = peer.peek(&mut [0]);
    peer.set_nonblocking(false)?;
    match pending {
        Err(e) if e.kind() == ErrorKind::WouldBlock => peer.write_all(line),
        Err(e) => Err(e),
        Ok(_) => Err(invalid()),
    }
}

pub(super) fn receive(
    stream: TcpStream,
    max_checks: u8,
    required: bool,
    wait: Duration,
) -> io::Result<Result<String, Failure>> {
    let mut reader = BufReader::new(stream);
    let mut previous = None;
    for count in 0..=max_checks {
        let line = frame(&mut reader, wait, LIMIT)?;
        if !reader.buffer().is_empty() {
            return Err(invalid());
        }
        if !line.starts_with(b"OPENAPE-CHECK") {
            let reply: Result<String, Failure> = serde_json::from_slice(&line)?;
            if required && count != max_checks && reply.is_ok() {
                return Err(invalid());
            }
            return Ok(reply);
        }
        let challenge = nonce(&line)?;
        if count == max_checks || previous == Some(challenge) {
            return Err(invalid());
        }
        echo(reader.get_mut(), &line)?;
        previous = Some(challenge);
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        net::{Shutdown, TcpListener},
    };

    fn pair() -> io::Result<(TcpStream, TcpStream)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let client = TcpStream::connect(listener.local_addr()?)?;
        let (peer, _) = listener.accept()?;
        peer.set_read_timeout(Some(Duration::from_secs(3)))?;
        Ok((client, peer))
    }

    #[test]
    fn feed_header_requires_a_complete_bounded_line_within_budget() -> io::Result<()> {
        let wait = Duration::from_secs(2);
        for (size, valid) in [(4095, true), (4096, false)] {
            let (client, mut peer) = pair()?;
            writeln!(peer, "{}", "x".repeat(size))?;
            assert_eq!(feed_header(client, wait).is_ok(), valid);
        }
        let (client, mut peer) = pair()?;
        peer.write_all(b"OPENAPE-FEED-1")?;
        peer.shutdown(Shutdown::Write)?;
        assert_eq!(
            feed_header(client, wait).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        let (client, mut peer) = pair()?;
        writeln!(peer, "OPENAPE-FEED-1")?;
        assert_eq!(
            feed_header(client, Duration::ZERO).unwrap_err().kind(),
            ErrorKind::TimedOut
        );
        Ok(())
    }

    #[test]
    fn partial_second_probe_times_out_without_echo() -> io::Result<()> {
        let (client, mut peer) = pair()?;
        let first = b"OPENAPE-CHECK 0000000000000001\n";
        peer.write_all(first)?;
        let worker =
            std::thread::spawn(move || receive(client, 2, true, Duration::from_millis(300)));
        let mut echoed = [0; 32];
        peer.read_exact(&mut echoed[..first.len()])?;
        assert_eq!(&echoed[..first.len()], first);
        peer.write_all(b"OPENAPE-CHECK 0000000000000002")?;
        let err = worker.join().unwrap().unwrap_err();
        assert!(matches!(
            err.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut
        ));
        assert_eq!(peer.read(&mut echoed)?, 0);
        Ok(())
    }

    #[test]
    fn half_closed_peer_cannot_complete_another_check() -> io::Result<()> {
        let (mut client, mut peer) = pair()?;
        peer.shutdown(Shutdown::Write)?;
        client.set_read_timeout(Some(Duration::from_secs(2)))?;
        assert_eq!(client.peek(&mut [0])?, 0);
        assert!(echo(&mut client, b"OPENAPE-CHECK 0000000000000002\n").is_err());
        drop(client);
        assert_eq!(peer.read(&mut [0])?, 0);
        Ok(())
    }
}

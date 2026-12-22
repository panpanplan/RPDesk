use std::net::SocketAddr;
use std::time::Duration;
use rand::Rng;
use tokio::net::UdpSocket;

#[derive(Debug, thiserror::Error)]
pub enum StunError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("stun timeout")]
    Timeout,
    #[error("bad stun response")]
    BadResponse,
}

const MAGIC: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_XOR_MAPPED: u16 = 0x0020;
const ATTR_MAPPED: u16 = 0x0001;

/// 在给定 socket 上向 STUN 服务器发 binding request，返回公网反射地址（srflx）。
pub async fn srflx(socket: &UdpSocket, stun_server: SocketAddr) -> Result<SocketAddr, StunError> {
    let mut tid = [0u8; 12];
    rand::rng().fill(&mut tid);
    let mut req = Vec::with_capacity(20);
    req.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    req.extend_from_slice(&0u16.to_be_bytes());
    req.extend_from_slice(&MAGIC.to_be_bytes());
    req.extend_from_slice(&tid);
    socket.send_to(&req, stun_server).await?;

    let mut buf = [0u8; 512];
    let (n, _) = tokio::time::timeout(Duration::from_secs(3), socket.recv_from(&mut buf))
        .await
        .map_err(|_| StunError::Timeout)??;
    parse_mapped(&buf[..n], &tid)
}

fn parse_mapped(buf: &[u8], tid: &[u8; 12]) -> Result<SocketAddr, StunError> {
    if buf.len() < 20 {
        return Err(StunError::BadResponse);
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if msg_type != BINDING_SUCCESS {
        return Err(StunError::BadResponse);
    }
    if &buf[8..20] != tid {
        return Err(StunError::BadResponse);
    }
    let mut pos = 20;
    let end = 20 + msg_len.min(buf.len() - 20);
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        let val = &buf[pos + 4..(pos + 4 + attr_len).min(end)];
        if attr_type == ATTR_XOR_MAPPED && val.len() >= 8 {
            let port = u16::from_be_bytes([val[2], val[3]]) ^ (MAGIC >> 16) as u16;
            let ip = [
                val[4] ^ (MAGIC >> 24) as u8,
                val[5] ^ (MAGIC >> 16) as u8,
                val[6] ^ (MAGIC >> 8) as u8,
                val[7] ^ MAGIC as u8,
            ];
            return Ok(SocketAddr::from((ip, port)));
        }
        if attr_type == ATTR_MAPPED && val.len() >= 8 {
            let port = u16::from_be_bytes([val[2], val[3]]);
            let ip = [val[4], val[5], val[6], val[7]];
            return Ok(SocketAddr::from((ip, port)));
        }
        pos += 4 + ((attr_len + 3) & !3);
    }
    Err(StunError::BadResponse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success_response(tid: &[u8; 12], xor_ip: [u8; 4], xor_port: u16) -> Vec<u8> {
        let mut val = vec![0u8, 1];
        val.extend_from_slice(&(xor_port ^ (MAGIC >> 16) as u16).to_be_bytes());
        for i in 0..4 {
            val.push(xor_ip[i] ^ ((MAGIC >> (24 - 8 * i)) as u8));
        }
        let mut body = Vec::new();
        body.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
        body.extend_from_slice(&(val.len() as u16).to_be_bytes());
        body.extend_from_slice(&val);
        let mut msg = Vec::new();
        msg.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        msg.extend_from_slice(&(body.len() as u16).to_be_bytes());
        msg.extend_from_slice(&MAGIC.to_be_bytes());
        msg.extend_from_slice(tid);
        msg.extend_from_slice(&body);
        msg
    }

    #[test]
    fn parses_xor_mapped_address() {
        let tid = [7u8; 12];
        let ip = [203, 0, 113, 5];
        let port = 12345;
        let msg = success_response(&tid, ip, port);
        let addr = parse_mapped(&msg, &tid).unwrap();
        assert_eq!(addr, SocketAddr::from((ip, port)));
    }

    #[test]
    fn rejects_wrong_tid() {
        let msg = success_response(&[7u8; 12], [1, 2, 3, 4], 100);
        assert!(parse_mapped(&msg, &[9u8; 12]).is_err());
    }

    #[test]
    fn rejects_non_success() {
        let mut msg = success_response(&[7u8; 12], [1, 2, 3, 4], 100);
        msg[0] = 0x01;
        msg[1] = 0x11;
        assert!(parse_mapped(&msg, &[7u8; 12]).is_err());
    }
}
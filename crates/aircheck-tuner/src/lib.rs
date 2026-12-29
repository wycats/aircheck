//! `aircheck-tuner`: HDHomeRun ATSC 1.0 network tuner client.
//!
//! Implements both:
//! - SiliconDust's native TCP **port `65001`** TLV control protocol (`GET`/`SET` with
//!   IEEE 802.3 little-endian CRC-32) for hardware PID filtering, unlocked UDP capture
//!   with automatic primary-DVR preemption, and live `/tunerN/debug` telemetry.
//! - Read-only HTTP status discovery (`/discover.json`, `/status.json`, `/lineup.json`)
//!   and explicit HTTP `:5004` streaming for bounded/one-shot captures.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const CONTROL_PORT: u16 = 65001;
const TYPE_GETSET_REQ: u16 = 0x0004;
const TYPE_GETSET_RPY: u16 = 0x0005;
const TAG_GETSET_NAME: u8 = 0x03;
const TAG_GETSET_VALUE: u8 = 0x04;
const TAG_ERROR_MESSAGE: u8 = 0x05;

/// Device identity from `GET http://<host>/discover.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DiscoverInfo {
    pub friendly_name: Option<String>,
    pub model_number: Option<String>,
    pub firmware_name: Option<String>,
    pub firmware_version: Option<String>,
    #[serde(rename = "DeviceID")]
    pub device_id: Option<String>,
    #[serde(rename = "BaseURL")]
    pub base_url: Option<String>,
    pub tuner_count: Option<usize>,
}

/// One tuner entry from `GET http://<host>/status.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TunerStatusEntry {
    pub resource: String,
    pub vct_number: Option<String>,
    pub vct_name: Option<String>,
    pub frequency: Option<u64>,
    pub signal_strength_percent: Option<u8>,
    pub signal_quality_percent: Option<u8>,
    pub symbol_quality_percent: Option<u8>,
    #[serde(rename = "TargetIP")]
    pub target_ip: Option<String>,
    pub network_rate: Option<u64>,
}

/// IEEE 802.3 CRC-32 (LSB-first, poly 0xEDB88320) used by SiliconDust port 65001 packets.
fn ieee_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn encode_tlv(tag: u8, value: &[u8], out: &mut Vec<u8>) {
    out.push(tag);
    let len = value.len();
    if len < 128 {
        out.push(len as u8);
    } else {
        out.push(((len & 0x7F) as u8) | 0x80);
        out.push((len >> 7) as u8);
    }
    out.extend_from_slice(value);
}

fn build_getset_packet(name: &str, value: Option<&str>) -> Vec<u8> {
    let mut payload = Vec::new();
    let mut name_bytes = name.as_bytes().to_vec();
    name_bytes.push(0);
    encode_tlv(TAG_GETSET_NAME, &name_bytes, &mut payload);
    if let Some(val) = value {
        let mut val_bytes = val.as_bytes().to_vec();
        val_bytes.push(0);
        encode_tlv(TAG_GETSET_VALUE, &val_bytes, &mut payload);
    }

    let mut pkt = Vec::with_capacity(4 + payload.len() + 4);
    pkt.extend_from_slice(&TYPE_GETSET_REQ.to_be_bytes());
    pkt.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&payload);
    let crc = ieee_crc32(&pkt);
    pkt.extend_from_slice(&crc.to_le_bytes());
    pkt
}

/// Client for SiliconDust HDHomeRun native TCP port `65001` control + HTTP status API.
#[derive(Debug, Clone)]
pub struct HdHomeRunClient {
    pub host: String,
}

impl HdHomeRunClient {
    /// Accepts either a bare host/IP (`tuner.local`) or URL (`http://tuner.local`).
    pub fn new(host_or_url: &str) -> Self {
        let trimmed = host_or_url
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let host = trimmed
            .split('/')
            .next()
            .unwrap_or(trimmed)
            .split(':')
            .next()
            .unwrap_or(trimmed)
            .to_string();
        Self { host }
    }

    pub fn discover(&self) -> io::Result<DiscoverInfo> {
        let url = format!("http://{}/discover.json", self.host);
        ureq::get(&url)
            .timeout(Duration::from_secs(4))
            .call()
            .map_err(|e| io::Error::other(e.to_string()))?
            .into_json()
    }

    pub fn status(&self) -> io::Result<Vec<TunerStatusEntry>> {
        let url = format!("http://{}/status.json", self.host);
        ureq::get(&url)
            .timeout(Duration::from_secs(4))
            .call()
            .map_err(|e| io::Error::other(e.to_string()))?
            .into_json()
    }

    /// Executes a `GET` over native TCP port `65001`.
    pub fn control_get(&self, name: &str) -> io::Result<String> {
        self.control_cmd(name, None)
    }

    /// Executes a `SET` over native TCP port `65001`.
    pub fn control_set(&self, name: &str, value: &str) -> io::Result<String> {
        self.control_cmd(name, Some(value))
    }

    fn control_cmd(&self, name: &str, value: Option<&str>) -> io::Result<String> {
        let addr = format!("{}:{}", self.host, CONTROL_PORT);
        let mut stream = TcpStream::connect(&addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(4)))?;
        stream.set_write_timeout(Some(Duration::from_secs(4)))?;

        let req = build_getset_packet(name, value);
        stream.write_all(&req)?;

        let mut hdr = [0u8; 4];
        stream.read_exact(&mut hdr)?;
        let msg_type = u16::from_be_bytes([hdr[0], hdr[1]]);
        let payload_len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
        if msg_type != TYPE_GETSET_RPY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected HDHomeRun reply type {msg_type:#06x}"),
            ));
        }

        let mut rest = vec![0u8; payload_len + 4];
        stream.read_exact(&mut rest)?;

        // Verify trailing IEEE 802.3 CRC-32
        let mut full = Vec::with_capacity(4 + payload_len);
        full.extend_from_slice(&hdr);
        full.extend_from_slice(&rest[..payload_len]);
        let expected_crc = u32::from_le_bytes(rest[payload_len..].try_into().unwrap());
        if ieee_crc32(&full) != expected_crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HDHomeRun control reply CRC mismatch",
            ));
        }

        // Parse TLVs
        let payload = &rest[..payload_len];
        let mut off = 0;
        let mut out_val = String::new();
        while off + 2 <= payload.len() {
            let tag = payload[off];
            off += 1;
            let mut vlen = payload[off] as usize;
            off += 1;
            if (vlen & 0x80) != 0 {
                if off >= payload.len() {
                    break;
                }
                vlen = (vlen & 0x7F) | ((payload[off] as usize) << 7);
                off += 1;
            }
            if off + vlen > payload.len() {
                break;
            }
            let raw = &payload[off..off + vlen];
            off += vlen;
            let s = String::from_utf8_lossy(raw).trim_end_matches('\0').to_string();
            match tag {
                TAG_GETSET_VALUE => out_val = s,
                TAG_ERROR_MESSAGE => {
                    return Err(io::Error::other(format!("HDHomeRun error: {s}")));
                }
                _ => {}
            }
        }
        Ok(out_val)
    }

    /// Discovers the local LAN IPv4 address used to reach this HDHomeRun (for UDP target binding).
    pub fn local_ip_for_tuner(&self) -> io::Result<IpAddr> {
        let probe = UdpSocket::bind("0.0.0.0:0")?;
        probe.connect(format!("{}:{}", self.host, CONTROL_PORT))?;
        Ok(probe.local_addr()?.ip())
    }

    /// Returns `true` when `tunerN` has neither a `lockkey` nor an active `target`.
    pub fn tuner_is_free(&self, tuner_index: u8) -> io::Result<bool> {
        let lock = self.control_get(&format!("/tuner{tuner_index}/lockkey"))?;
        if lock != "none" {
            return Ok(false);
        }
        let target = self.control_get(&format!("/tuner{tuner_index}/target"))?;
        Ok(target == "none")
    }

    /// Opens an explicit HTTP `:5004` stream (`/auto/ch<rf>` or `/auto/v<major>.<minor>`).
    pub fn open_http_stream(&self, path: &str) -> io::Result<Box<dyn Read + Send>> {
        let url = format!("http://{}:5004/{}", self.host, path.trim_start_matches('/'));
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(15))
            .build();
        let resp = agent
            .get(&url)
            .call()
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Box::new(resp.into_reader()))
    }
}

/// Guarded unlocked port `65001` UDP capture handle.
///
/// Enforces the critical cleanup invariant: on drop/release, clears `/tunerN/target`
/// and `/tunerN/channel` **only if** the tuner's current target still matches our own
/// `udp://<ip>:<port>` endpoint, so a preempting primary DVR stream is never disturbed.
pub struct UnlockedUdpCapture {
    client: HdHomeRunClient,
    tuner_index: u8,
    target_uri: String,
    socket: UdpSocket,
    released: bool,
}

impl UnlockedUdpCapture {
    pub fn start(
        client: HdHomeRunClient,
        tuner_index: u8,
        rf_channel: u16,
        pid_filter: Option<&str>,
        bind_port: u16,
    ) -> io::Result<Self> {
        // Verify tuner is not currently locked or streaming to another client.
        if !client.tuner_is_free(tuner_index)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("tuner{tuner_index} is busy"),
            ));
        }

        let local_ip = client.local_ip_for_tuner()?;
        let socket = UdpSocket::bind(SocketAddr::new(local_ip, bind_port))?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        let local_port = socket.local_addr()?.port();
        let target_uri = format!("udp://{local_ip}:{local_port}");

        client.control_set(&format!("/tuner{tuner_index}/channel"), &format!("auto:{rf_channel}"))?;
        let filter_spec = pid_filter.unwrap_or("0x0000-0x1FFF");
        client.control_set(&format!("/tuner{tuner_index}/filter"), filter_spec)?;
        client.control_set(&format!("/tuner{tuner_index}/target"), &target_uri)?;

        Ok(Self {
            client,
            tuner_index,
            target_uri,
            socket,
            released: false,
        })
    }

    pub fn target_uri(&self) -> &str {
        &self.target_uri
    }

    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.recv(buf)
    }

    /// Checks whether the tuner is still streaming to us (`true`) or was preempted (`false`).
    pub fn still_owns_target(&self) -> io::Result<bool> {
        let cur = self.client.control_get(&format!("/tuner{}/target", self.tuner_index))?;
        Ok(cur == self.target_uri)
    }

    pub fn debug_telemetry(&self) -> io::Result<String> {
        self.client.control_get(&format!("/tuner{}/debug", self.tuner_index))
    }

    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        // CRITICAL INVARIANT: only clear tuner target/channel if we still own it!
        if self.still_owns_target().unwrap_or(false) {
            let _ = self
                .client
                .control_set(&format!("/tuner{}/target", self.tuner_index), "none");
            let _ = self
                .client
                .control_set(&format!("/tuner{}/channel", self.tuner_index), "none");
            let _ = self
                .client
                .control_set(&format!("/tuner{}/filter", self.tuner_index), "0x0000-0x1FFF");
        }
    }
}

impl Drop for UnlockedUdpCapture {
    fn drop(&mut self) {
        self.release();
    }
}

/// Extracts `(ss, snq, seq)` RF percentages from HDHomeRun `/tunerN/debug` output.
pub fn parse_debug_telemetry(raw: &str) -> (Option<u8>, Option<u8>, Option<u8>) {
    let mut ss = None;
    let mut snq = None;
    let mut seq = None;
    for token in raw.split_whitespace() {
        if let Some(v) = token.strip_prefix("ss=") {
            ss = v.parse::<u8>().ok();
        } else if let Some(v) = token.strip_prefix("snq=") {
            snq = v.parse::<u8>().ok();
        } else if let Some(v) = token.strip_prefix("seq=") {
            seq = v.parse::<u8>().ok();
        }
    }
    (ss, snq, seq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_getset_packet_with_valid_ieee_crc() {
        let pkt = build_getset_packet("/sys/model", None);
        assert_eq!(u16::from_be_bytes([pkt[0], pkt[1]]), TYPE_GETSET_REQ);
        let len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
        assert_eq!(pkt.len(), 4 + len + 4);
        let crc = u32::from_le_bytes(pkt[4 + len..].try_into().unwrap());
        assert_eq!(ieee_crc32(&pkt[..4 + len]), crc);
    }

    #[test]
    fn normalizes_host_from_url_or_bare_ip() {
        assert_eq!(HdHomeRunClient::new("http://tuner.local:5004/auto/ch24").host, "tuner.local");
        assert_eq!(HdHomeRunClient::new("tuner.local").host, "tuner.local");
    }

    #[test]
    fn parses_debug_rf_telemetry_tokens() {
        let sample = "tun: ch=8vsb:533000000 lock=8vsb:533000000 ss=74 snq=69 seq=100 bps=19392658\ndev: bps=5850000";
        assert_eq!(parse_debug_telemetry(sample), (Some(74), Some(69), Some(100)));
    }
}

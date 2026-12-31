//! `aircheck-tuner`: HDHomeRun ATSC 1.0 network tuner client.
//!
//! Implements both:
//! - SiliconDust's native TCP **port `65001`** TLV control protocol (`GET`/`SET` with
//!   IEEE 802.3 little-endian CRC-32) for bounded-timeout control, hardware PID filtering
//!   (including wire-driven `--filter auto` discovery via `PAT`/`TVCT`/`MGT`/`PMT`),
//!   unlocked UDP capture with automatic primary-DVR preemption, and decoupled background
//!   `/tunerN/debug` telemetry polling.
//! - Read-only HTTP status discovery (`/discover.json`, `/status.json`, `/lineup.json`)
//!   and explicit HTTP `:5004` streaming for bounded/one-shot captures.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aircheck_wire::{WireDemuxer, WireEvent};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};

pub const CONTROL_PORT: u16 = 65001;
pub const FULL_MUX_FILTER: &str = "0x0000-0x1FFF";
pub const MAX_HARDWARE_FILTER_RANGES: usize = 16;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const IO_TIMEOUT: Duration = Duration::from_secs(4);
const UDP_RECV_BUFFER_BYTES: usize = 4 * 1024 * 1024;

const TYPE_GETSET_REQ: u16 = 0x0004;
const TYPE_GETSET_RPY: u16 = 0x0005;
const TAG_GETSET_NAME: u8 = 0x03;
const TAG_GETSET_VALUE: u8 = 0x04;
const TAG_ERROR_MESSAGE: u8 = 0x05;

/// Typed tuner control/transport error distinguishing busy tuners and transient LAN drops
/// from fatal protocol or argument errors.
#[derive(Debug)]
pub enum TunerError {
    /// Tuner is currently locked or actively streaming to another client (e.g., primary DVR).
    Busy(String),
    /// Transient network reachability or timeout error (e.g., Wi-Fi drop, No route to host).
    TransientNetwork(String),
    /// Malformed or unexpected response from the tuner control/HTTP API.
    Protocol(String),
    /// Caller supplied invalid arguments (e.g., missing RF channel).
    InvalidInput(String),
    /// Local I/O error unrelated to network reachability.
    Io(io::Error),
}

impl TunerError {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Busy(_))
    }

    /// Returns `true` when polite backoff & retry is appropriate under `--auto-resume`.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Busy(_) | Self::TransientNetwork(_))
    }

    pub fn into_io_error(self) -> io::Error {
        match self {
            Self::Busy(msg) => io::Error::new(io::ErrorKind::WouldBlock, msg),
            Self::TransientNetwork(msg) => io::Error::new(io::ErrorKind::TimedOut, msg),
            Self::Protocol(msg) => io::Error::new(io::ErrorKind::InvalidData, msg),
            Self::InvalidInput(msg) => io::Error::new(io::ErrorKind::InvalidInput, msg),
            Self::Io(err) => err,
        }
    }
}

impl fmt::Display for TunerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(m) => write!(f, "tuner busy: {m}"),
            Self::TransientNetwork(m) => write!(f, "transient tuner network error: {m}"),
            Self::Protocol(m) => write!(f, "tuner protocol error: {m}"),
            Self::InvalidInput(m) => write!(f, "invalid tuner argument: {m}"),
            Self::Io(e) => write!(f, "tuner I/O error: {e}"),
        }
    }
}

impl std::error::Error for TunerError {}

fn classify_io_error(err: io::Error) -> TunerError {
    use io::ErrorKind::*;
    let is_transient_kind = matches!(
        err.kind(),
        TimedOut
            | ConnectionRefused
            | ConnectionReset
            | ConnectionAborted
            | NotConnected
            | BrokenPipe
            | AddrNotAvailable
            | Interrupted
            | WouldBlock
            | HostUnreachable
            | NetworkUnreachable
    );
    // Catch OS-level EHOSTUNREACH (113 Linux / 65 macOS / 10065 Win) & ENETUNREACH (101 / 51 / 10051)
    let is_transient_os = matches!(err.raw_os_error(), Some(51 | 65 | 101 | 113 | 10051 | 10065));
    if is_transient_kind || is_transient_os {
        TunerError::TransientNetwork(err.to_string())
    } else {
        TunerError::Io(err)
    }
}

fn classify_ureq_error(err: ureq::Error) -> TunerError {
    match err {
        ureq::Error::Status(503, resp) => TunerError::Busy(format!(
            "HTTP 503 Service Unavailable ({})",
            resp.status_text()
        )),
        ureq::Error::Status(code, resp) => {
            TunerError::Protocol(format!("HTTP {code} {}", resp.status_text()))
        }
        ureq::Error::Transport(t) => TunerError::TransientNetwork(t.to_string()),
    }
}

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

/// Mode for wire-driven hardware PID filter auto-discovery (`--filter auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoFilterMode {
    /// Primary program (`PMT` + video/audio/SCTE-35) plus `PAT (0x0000)`, `PSIP (0x1FFB)`,
    /// and all `MGT`-declared `EIT`/`ETT` PIDs.
    Primary,
    /// All programs on the RF carrier (`PAT`, `PSIP`, all `PMT`s, all elementary streams,
    /// and all `MGT`-declared `EIT`/`ETT` PIDs, excluding null PID `0x1FFF`).
    All,
}

/// Result of wire-driven auto PID filter discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoFilterResult {
    pub filter_spec: String,
    pub discovered_programs: Vec<u16>,
    pub selected_programs: Vec<u16>,
    pub psip_guide_pids: Vec<u16>,
    pub fell_back_to_full_mux: bool,
}

/// Sample emitted by the decoupled background `/tunerN/debug` telemetry poller.
#[derive(Debug, Clone)]
pub struct TelemetrySample {
    pub observed_at_utc_ms: i64,
    pub signal_strength: Option<u8>,
    pub signal_quality: Option<u8>,
    pub symbol_quality: Option<u8>,
    pub raw_status: String,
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

    fn resolve_control_addr(&self) -> Result<SocketAddr, TunerError> {
        let mut addrs = (self.host.as_str(), CONTROL_PORT)
            .to_socket_addrs()
            .map_err(classify_io_error)?;
        // Prefer IPv4 when available to match HDHomeRun UDP target binding.
        let mut first = None;
        for addr in &mut addrs {
            if addr.is_ipv4() {
                return Ok(addr);
            }
            if first.is_none() {
                first = Some(addr);
            }
        }
        first.ok_or_else(|| {
            TunerError::TransientNetwork(format!("failed to resolve {}:{}", self.host, CONTROL_PORT))
        })
    }

    pub fn discover(&self) -> Result<DiscoverInfo, TunerError> {
        let url = format!("http://{}/discover.json", self.host);
        ureq::get(&url)
            .timeout(IO_TIMEOUT)
            .call()
            .map_err(classify_ureq_error)?
            .into_json()
            .map_err(|e| TunerError::Protocol(e.to_string()))
    }

    pub fn status(&self) -> Result<Vec<TunerStatusEntry>, TunerError> {
        let url = format!("http://{}/status.json", self.host);
        ureq::get(&url)
            .timeout(IO_TIMEOUT)
            .call()
            .map_err(classify_ureq_error)?
            .into_json()
            .map_err(|e| TunerError::Protocol(e.to_string()))
    }

    /// Executes a `GET` over native TCP port `65001` with bounded connect/read/write timeouts.
    pub fn control_get(&self, name: &str) -> Result<String, TunerError> {
        self.control_cmd(name, None)
    }

    /// Executes a `SET` over native TCP port `65001` with bounded connect/read/write timeouts.
    pub fn control_set(&self, name: &str, value: &str) -> Result<String, TunerError> {
        self.control_cmd(name, Some(value))
    }

    fn control_cmd(&self, name: &str, value: Option<&str>) -> Result<String, TunerError> {
        let sock_addr = self.resolve_control_addr()?;
        let mut stream =
            TcpStream::connect_timeout(&sock_addr, CONNECT_TIMEOUT).map_err(classify_io_error)?;
        stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .map_err(classify_io_error)?;
        stream
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(classify_io_error)?;

        let req = build_getset_packet(name, value);
        stream.write_all(&req).map_err(classify_io_error)?;

        let mut hdr = [0u8; 4];
        stream.read_exact(&mut hdr).map_err(classify_io_error)?;
        let msg_type = u16::from_be_bytes([hdr[0], hdr[1]]);
        let payload_len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
        if msg_type != TYPE_GETSET_RPY {
            return Err(TunerError::Protocol(format!(
                "unexpected HDHomeRun reply type {msg_type:#06x}"
            )));
        }

        let mut rest = vec![0u8; payload_len + 4];
        stream.read_exact(&mut rest).map_err(classify_io_error)?;

        // Verify trailing IEEE 802.3 CRC-32
        let mut full = Vec::with_capacity(4 + payload_len);
        full.extend_from_slice(&hdr);
        full.extend_from_slice(&rest[..payload_len]);
        let expected_crc = u32::from_le_bytes(rest[payload_len..].try_into().unwrap());
        if ieee_crc32(&full) != expected_crc {
            return Err(TunerError::Protocol(
                "HDHomeRun control reply CRC mismatch".to_string(),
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
            let s = String::from_utf8_lossy(raw)
                .trim_end_matches('\0')
                .to_string();
            match tag {
                TAG_GETSET_VALUE => out_val = s,
                TAG_ERROR_MESSAGE => {
                    let lower = s.to_ascii_lowercase();
                    if lower.contains("locked") || lower.contains("in use") || lower.contains("busy")
                    {
                        return Err(TunerError::Busy(format!("HDHomeRun error: {s}")));
                    }
                    return Err(TunerError::Protocol(format!("HDHomeRun error: {s}")));
                }
                _ => {}
            }
        }
        Ok(out_val)
    }

    /// Discovers the local LAN IPv4 address used to reach this HDHomeRun (for UDP target binding).
    pub fn local_ip_for_tuner(&self) -> Result<IpAddr, TunerError> {
        let sock_addr = self.resolve_control_addr()?;
        let probe = UdpSocket::bind("0.0.0.0:0").map_err(classify_io_error)?;
        probe.connect(sock_addr).map_err(classify_io_error)?;
        Ok(probe.local_addr().map_err(classify_io_error)?.ip())
    }

    /// Returns `true` when `tunerN` has neither a `lockkey` nor an active `target`.
    pub fn tuner_is_free(&self, tuner_index: u8) -> Result<bool, TunerError> {
        let lock = self.control_get(&format!("/tuner{tuner_index}/lockkey"))?;
        if lock != "none" {
            return Ok(false);
        }
        let target = self.control_get(&format!("/tuner{tuner_index}/target"))?;
        Ok(target == "none")
    }

    /// Opens an explicit HTTP `:5004` stream (`/auto/ch<rf>` or `/auto/v<major>.<minor>`).
    pub fn open_http_stream(&self, path: &str) -> Result<Box<dyn Read + Send>, TunerError> {
        let url = format!("http://{}:5004/{}", self.host, path.trim_start_matches('/'));
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(15))
            .build();
        let resp = agent.get(&url).call().map_err(classify_ureq_error)?;
        Ok(Box::new(resp.into_reader()))
    }
}

/// RAII rollback guard ensuring a partially configured tuner is released if setup fails
/// between `SET channel` and `SET target`.
struct SetupGuard<'a> {
    client: &'a HdHomeRunClient,
    tuner_index: u8,
    armed: bool,
}

impl<'a> SetupGuard<'a> {
    fn arm(client: &'a HdHomeRunClient, tuner_index: u8) -> Self {
        Self {
            client,
            tuner_index,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SetupGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self
                .client
                .control_set(&format!("/tuner{}/target", self.tuner_index), "none");
            let _ = self
                .client
                .control_set(&format!("/tuner{}/channel", self.tuner_index), "none");
            let _ = self
                .client
                .control_set(&format!("/tuner{}/filter", self.tuner_index), FULL_MUX_FILTER);
        }
    }
}

fn bind_large_udp_socket(addr: SocketAddr) -> Result<UdpSocket, TunerError> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).map_err(classify_io_error)?;
    // Best-effort 4 MiB receive buffer (~1.6s of full 19.39 Mbps mux); OS may clamp to rmem_max.
    let _ = sock.set_recv_buffer_size(UDP_RECV_BUFFER_BYTES);
    sock.bind(&addr.into()).map_err(classify_io_error)?;
    let std_sock: UdpSocket = sock.into();
    std_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(classify_io_error)?;
    Ok(std_sock)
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
    applied_filter: String,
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
    ) -> Result<Self, TunerError> {
        if !client.tuner_is_free(tuner_index)? {
            return Err(TunerError::Busy(format!("tuner{tuner_index} is busy")));
        }

        let local_ip = client.local_ip_for_tuner()?;
        let socket = bind_large_udp_socket(SocketAddr::new(local_ip, bind_port))?;
        let local_port = socket.local_addr().map_err(classify_io_error)?.port();
        let target_uri = format!("udp://{local_ip}:{local_port}");

        let mut guard = SetupGuard::arm(&client, tuner_index);
        client.control_set(
            &format!("/tuner{tuner_index}/channel"),
            &format!("auto:{rf_channel}"),
        )?;
        let filter_spec = pid_filter.unwrap_or(FULL_MUX_FILTER);
        client.control_set(&format!("/tuner{tuner_index}/filter"), filter_spec)?;
        client.control_set(&format!("/tuner{tuner_index}/target"), &target_uri)?;
        guard.disarm();
        drop(guard);

        Ok(Self {
            client,
            tuner_index,
            target_uri,
            applied_filter: filter_spec.to_string(),
            socket,
            released: false,
        })
    }

    pub fn client(&self) -> &HdHomeRunClient {
        &self.client
    }

    pub fn tuner_index(&self) -> u8 {
        self.tuner_index
    }

    pub fn target_uri(&self) -> &str {
        &self.target_uri
    }

    pub fn applied_filter(&self) -> &str {
        &self.applied_filter
    }

    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.recv(buf)
    }

    /// Updates the hardware PID filter on the live tuner and drains any queued stale UDP packets.
    pub fn set_filter(&mut self, filter_spec: &str) -> Result<(), TunerError> {
        self.client
            .control_set(&format!("/tuner{}/filter", self.tuner_index), filter_spec)?;
        self.applied_filter = filter_spec.to_string();
        self.drain_queued_udp();
        Ok(())
    }

    fn drain_queued_udp(&self) {
        if self.socket.set_nonblocking(true).is_ok() {
            let mut trash = [0u8; 4096];
            for _ in 0..256 {
                match self.socket.recv(&mut trash) {
                    Ok(n) if n > 0 => continue,
                    _ => break,
                }
            }
            let _ = self.socket.set_nonblocking(false);
            let _ = self.socket.set_read_timeout(Some(Duration::from_secs(2)));
        }
    }

    /// Performs two-stage wire-driven PID discovery (`PAT` + `TVCT` + `MGT` -> target `PMT`s)
    /// and applies the resulting coalesced hardware PID filter (`<= 16` ranges).
    ///
    /// Automatically captures broadcaster-specific `EIT`/`ETT` PIDs declared in `MGT`
    /// (e.g., `0x1388..0x13F3` on CBS as well as `0x1D00..0x1E80` on ABC/NBC/FOX/ION).
    /// Falls back safely to `0x0000-0x1FFF` if `PAT` cannot be discovered within timeout.
    pub fn apply_auto_filter(&mut self, mode: AutoFilterMode) -> Result<AutoFilterResult, TunerError> {
        // Stage 1: PAT (0x0000) + PSIP base (0x1FFB) only (~50 kbps)
        self.set_filter("0x0000 0x1FFB")?;

        let mut demux = WireDemuxer::new();
        let mut events = Vec::new();
        let mut buf = vec![0u8; 65536];

        let mut pat_programs: HashMap<u16, u16> = HashMap::new(); // prog -> pmt_pid
        let mut tvct_channels: Vec<(u16, u16, u16)> = Vec::new(); // (major, minor, prog)
        let mut mgt_guide_pids: BTreeSet<u16> = BTreeSet::new();
        let mut saw_pat = false;
        let mut saw_mgt = false;
        let mut saw_tvct = false;

        let stage1_deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < stage1_deadline {
            match self.socket.recv(&mut buf) {
                Ok(n) if n > 0 => {
                    demux.push_bytes(&buf[..n], &mut events);
                    for rec in events.drain(..) {
                        match rec.event {
                            WireEvent::PatChanged { table, .. } => {
                                for entry in table.entries {
                                    if entry.program_number != 0 {
                                        pat_programs.insert(entry.program_number, entry.pmt_pid);
                                    }
                                }
                                saw_pat = !pat_programs.is_empty();
                            }
                            WireEvent::PsipTvctChanged { table, .. } => {
                                tvct_channels.clear();
                                for ch in table.channels {
                                    if ch.program_number != 0 {
                                        tvct_channels.push((
                                            ch.major_channel,
                                            ch.minor_channel,
                                            ch.program_number,
                                        ));
                                    }
                                }
                                saw_tvct = true;
                            }
                            WireEvent::PsipMgtChanged { table, .. } => {
                                for entry in table.tables {
                                    // EIT-0..127 (0x0100..=0x017F) and ETT-0..127 (0x0200..=0x027F) + Channel ETT (0x0004)
                                    let is_guide = matches!(
                                        entry.table_type,
                                        0x0004 | 0x0100..=0x017F | 0x0200..=0x027F
                                    );
                                    if is_guide && entry.pid < 0x1FFF {
                                        mgt_guide_pids.insert(entry.pid);
                                    }
                                }
                                saw_mgt = true;
                            }
                            _ => {}
                        }
                    }
                    if saw_pat && saw_mgt && saw_tvct {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    if !self.still_owns_target()? {
                        return Err(TunerError::Busy("preempted during auto-filter discovery".into()));
                    }
                }
                Err(e) => return Err(classify_io_error(e)),
            }
        }

        if !saw_pat {
            self.set_filter(FULL_MUX_FILTER)?;
            return Ok(AutoFilterResult {
                filter_spec: FULL_MUX_FILTER.to_string(),
                discovered_programs: Vec::new(),
                selected_programs: Vec::new(),
                psip_guide_pids: mgt_guide_pids.into_iter().collect(),
                fell_back_to_full_mux: true,
            });
        }

        let mut discovered_programs: Vec<u16> = pat_programs.keys().copied().collect();
        discovered_programs.sort_unstable();

        let selected_programs: Vec<u16> = match mode {
            AutoFilterMode::All => discovered_programs.clone(),
            AutoFilterMode::Primary => {
                // Prefer lowest minor==1 virtual channel present in PAT, else lowest PAT program.
                tvct_channels.sort_unstable();
                let primary_prog = tvct_channels
                    .iter()
                    .find(|(_, minor, prog)| *minor == 1 && pat_programs.contains_key(prog))
                    .or_else(|| {
                        tvct_channels
                            .iter()
                            .find(|(_, _, prog)| pat_programs.contains_key(prog))
                    })
                    .map(|(_, _, prog)| *prog)
                    .or_else(|| discovered_programs.first().copied());
                primary_prog.into_iter().collect()
            }
        };

        // Stage 2: Pull target PMT(s) to discover exact Video, Audio, PCR, and SCTE-35 PIDs
        let mut stage2_pids: BTreeSet<u16> = BTreeSet::from([0x0000]);
        for prog in &selected_programs {
            if let Some(&pmt_pid) = pat_programs.get(prog) {
                stage2_pids.insert(pmt_pid);
            }
        }
        let stage2_filter = coalesce_pid_filter(
            &stage2_pids.iter().copied().collect::<Vec<_>>(),
            MAX_HARDWARE_FILTER_RANGES,
        );
        self.set_filter(&stage2_filter)?;

        let mut final_pids: BTreeSet<u16> = BTreeSet::from([0x0000, 0x1FFB]);
        final_pids.extend(mgt_guide_pids.iter().copied());
        let mut seen_pmts: BTreeSet<u16> = BTreeSet::new();

        let stage2_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < stage2_deadline && seen_pmts.len() < selected_programs.len() {
            match self.socket.recv(&mut buf) {
                Ok(n) if n > 0 => {
                    demux.push_bytes(&buf[..n], &mut events);
                    for rec in events.drain(..) {
                        if let WireEvent::PmtChanged { table, .. } = rec.event {
                            if selected_programs.contains(&table.program_number) {
                                if let Some(&pmt_pid) = pat_programs.get(&table.program_number) {
                                    final_pids.insert(pmt_pid);
                                }
                                if table.pcr_pid < 0x1FFF {
                                    final_pids.insert(table.pcr_pid);
                                }
                                for s in &table.streams {
                                    if s.pid < 0x1FFF {
                                        final_pids.insert(s.pid);
                                    }
                                }
                                seen_pmts.insert(table.program_number);
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    if !self.still_owns_target()? {
                        return Err(TunerError::Busy("preempted during PMT auto-filter discovery".into()));
                    }
                }
                Err(e) => return Err(classify_io_error(e)),
            }
        }

        if seen_pmts.is_empty() {
            self.set_filter(FULL_MUX_FILTER)?;
            return Ok(AutoFilterResult {
                filter_spec: FULL_MUX_FILTER.to_string(),
                discovered_programs,
                selected_programs,
                psip_guide_pids: mgt_guide_pids.into_iter().collect(),
                fell_back_to_full_mux: true,
            });
        }

        let pid_list: Vec<u16> = final_pids.into_iter().collect();
        let filter_spec = coalesce_pid_filter(&pid_list, MAX_HARDWARE_FILTER_RANGES);
        self.set_filter(&filter_spec)?;

        Ok(AutoFilterResult {
            filter_spec,
            discovered_programs,
            selected_programs,
            psip_guide_pids: mgt_guide_pids.into_iter().collect(),
            fell_back_to_full_mux: false,
        })
    }

    /// Checks whether the tuner is still streaming to us (`Ok(true)`), was preempted (`Ok(false)`),
    /// or failed due to a transient control-channel error (`Err`).
    pub fn still_owns_target(&self) -> Result<bool, TunerError> {
        let cur = self
            .client
            .control_get(&format!("/tuner{}/target", self.tuner_index))?;
        Ok(cur == self.target_uri)
    }

    pub fn debug_telemetry(&self) -> Result<String, TunerError> {
        self.client
            .control_get(&format!("/tuner{}/debug", self.tuner_index))
    }

    /// Spawns a decoupled background thread polling `/tunerN/debug` every `interval` so the
    /// hot UDP receive loop never stalls waiting on TCP control I/O.
    pub fn spawn_telemetry_poller(&self, interval: Duration) -> TelemetryPoller {
        let client = self.client.clone();
        let tuner_index = self.tuner_index;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel();

        let handle = thread::spawn(move || {
            let mut last = Instant::now();
            while !stop_bg.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(250));
                if stop_bg.load(Ordering::SeqCst) {
                    break;
                }
                if last.elapsed() >= interval {
                    last = Instant::now();
                    if let Ok(raw_status) = client.control_get(&format!("/tuner{tuner_index}/debug"))
                    {
                        let (ss, snq, seq_q) = parse_debug_telemetry(&raw_status);
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0);
                        let _ = tx.send(TelemetrySample {
                            observed_at_utc_ms: now_ms,
                            signal_strength: ss,
                            signal_quality: snq,
                            symbol_quality: seq_q,
                            raw_status,
                        });
                    }
                }
            }
        });

        TelemetryPoller {
            stop,
            rx,
            handle: Some(handle),
        }
    }

    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        // CRITICAL INVARIANT: only clear tuner target/channel if we still own it!
        if matches!(self.still_owns_target(), Ok(true)) {
            let _ = self
                .client
                .control_set(&format!("/tuner{}/target", self.tuner_index), "none");
            let _ = self
                .client
                .control_set(&format!("/tuner{}/channel", self.tuner_index), "none");
            let _ = self
                .client
                .control_set(&format!("/tuner{}/filter", self.tuner_index), FULL_MUX_FILTER);
        }
    }
}

impl Drop for UnlockedUdpCapture {
    fn drop(&mut self) {
        self.release();
    }
}

/// Handle to a background `/tunerN/debug` telemetry polling thread.
pub struct TelemetryPoller {
    stop: Arc<AtomicBool>,
    rx: Receiver<TelemetrySample>,
    handle: Option<JoinHandle<()>>,
}

impl TelemetryPoller {
    pub fn try_drain(&self) -> Vec<TelemetrySample> {
        let mut out = Vec::new();
        while let Ok(sample) = self.rx.try_recv() {
            out.push(sample);
        }
        out
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for TelemetryPoller {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Coalesces a list of PIDs into a space-separated HDHomeRun `/tunerN/filter` string
/// containing at most `max_ranges` entries (`<= 16` for HDFX-2US).
///
/// Adjacent PIDs are merged into `0xAAAA-0xBBBB` ranges; if the result still exceeds
/// `max_ranges`, the smallest adjacent gaps are greedily bridged so no required PID is dropped.
pub fn coalesce_pid_filter(pids: &[u16], max_ranges: usize) -> String {
    let mut unique: Vec<u16> = pids.iter().copied().filter(|&p| p < 0x1FFF).collect();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() {
        return FULL_MUX_FILTER.to_string();
    }

    let mut ranges: Vec<(u16, u16)> = Vec::new();
    for p in unique {
        if let Some(last) = ranges.last_mut() {
            if p <= last.1 + 1 {
                last.1 = p;
                continue;
            }
        }
        ranges.push((p, p));
    }

    let cap = max_ranges.max(1);
    while ranges.len() > cap {
        // Find adjacent pair with smallest gap and bridge them
        let mut best_idx = 0;
        let mut best_gap = u16::MAX;
        for i in 0..ranges.len() - 1 {
            let gap = ranges[i + 1].0 - ranges[i].1;
            if gap < best_gap {
                best_gap = gap;
                best_idx = i;
            }
        }
        let merged = (ranges[best_idx].0, ranges[best_idx + 1].1);
        ranges[best_idx] = merged;
        ranges.remove(best_idx + 1);
    }

    ranges
        .into_iter()
        .map(|(lo, hi)| {
            if lo == hi {
                format!("0x{lo:04X}")
            } else {
                format!("0x{lo:04X}-0x{hi:04X}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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
        assert_eq!(
            HdHomeRunClient::new("http://tuner.local:5004/auto/ch24").host,
            "tuner.local"
        );
        assert_eq!(HdHomeRunClient::new("tuner.local").host, "tuner.local");
    }

    #[test]
    fn parses_debug_rf_telemetry_tokens() {
        let sample = "tun: ch=8vsb:533000000 lock=8vsb:533000000 ss=74 snq=69 seq=100 bps=19392658\ndev: bps=5850000";
        assert_eq!(
            parse_debug_telemetry(sample),
            (Some(74), Some(69), Some(100))
        );
    }

    #[test]
    fn coalesces_cbs_and_abc_pids_within_hardware_range_cap() {
        // Real CBS RF 25 layout: PAT + prog3 + EIT 0x1388..0x138F + ETT 0x13EC..0x13F3 + PSIP
        let mut cbs = vec![0x0000, 0x0030, 0x0031, 0x0034, 0x0035, 0x1FFB];
        cbs.extend(0x1388..=0x138F);
        cbs.extend(0x13EC..=0x13F3);
        let spec = coalesce_pid_filter(&cbs, MAX_HARDWARE_FILTER_RANGES);
        assert_eq!(
            spec,
            "0x0000 0x0030-0x0031 0x0034-0x0035 0x1388-0x138F 0x13EC-0x13F3 0x1FFB"
        );

        // Enforce max_ranges by bridging smallest gaps without dropping any PID
        let scattered: Vec<u16> = (0..20).map(|i| 0x0100 + i * 4).collect();
        let capped = coalesce_pid_filter(&scattered, 4);
        assert!(capped.split_whitespace().count() <= 4);
        assert!(capped.contains("0x0100"));
        assert!(capped.contains("0x014C"));
    }

    #[test]
    fn classifies_transient_network_errors_as_retryable() {
        let e = classify_io_error(io::Error::from_raw_os_error(113)); // Linux EHOSTUNREACH
        assert!(e.is_retryable());
        assert!(!e.is_busy());
        let b = TunerError::Busy("locked".into());
        assert!(b.is_retryable());
        assert!(b.is_busy());
        let p = TunerError::Protocol("bad crc".into());
        assert!(!p.is_retryable());
    }
}

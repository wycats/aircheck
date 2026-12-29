---
stage: proposal
---

# RFC: Metadata Corpus Collector

## Summary

This RFC proposes `aircheck`'s foundational data-collection pipeline: a pixel-free ATSC 1.0 metadata corpus collector driven by a single sans-I/O Rust wire parser. It ingests both archived MPEG-TS recordings and live raw RF multiplexes from network tuners, discards MPEG-2 video pixels and AC-3 audio samples, and records every non-visual broadcast signal (`PAT`/`PMT`, `PMT 0x87`, PSIP `STT`/`TVCT`/`MGT`/`EIT`/`ETT`, `XDS`, display-ordered EIA-608 and CEA-708 captions, `DTG1` AFD, and AC-3 headers) as both typed events and compact raw wire payloads.

```sh
# 1. Ingest a recorded MPEG-TS file (single-program DVR recording or raw mux)
aircheck ingest ./sports-padded-episode.ts --out ./corpus/game-night

# 2. Passively capture a live raw RF multiplex alongside a household DVR
aircheck capture --tuner http://tuner.local --rf 24 --out ./corpus/rf24-prime
```

By stripping video macroblocks and audio sample payloads while keeping compact wire bytes alongside decoded events, a full 24-hour multi-subchannel RF multiplex shrinks from roughly 200 GB of raw transport stream to roughly 2–5 MB of durable, replayable metadata. This makes it practical to gather weeks of real broadcast truth across multiple RF towers and live sports events before designing commercial-boundary rules, Accurate Recording state machines, or positioned caption renderers.

## Motivation

Consumer DVRs in North America have spent two decades treating ATSC 1.0 broadcasts as opaque video pipes. Because North America lacks Europe's DVB-EIT Running Status trigger, most setups fall back to static cloud EPG schedules, blind manual padding around live sports, and CPU-heavy full-video commercial detection. Yet as documented in the [ATSC 1.0 Wire Baseline](../canon/atsc-wire-baseline.md), regulatory mandates and broadcast syndication pipelines leak substantial structural ground truth onto the unencrypted wire without ever decoding a video frame.

The problem is that building automation directly from a handful of spot checks produces fragile, station-specific approximations. In an early caption-verification experiment on a 75-minute sports-padded recording, the prototype assumed the target syndicated show would always sit near the tail of the file after a long overrun and scanned only the trailing minutes. That assumption worked when a game ran 40 minutes late, and failed completely on the next recording where the game ended on time: the target show aired cleanly in minutes 0 through 30, and late-night local news filled the entire trailing 45-minute pad.

Similar pitfalls wait behind every tempting shortcut. Station playout automation flips `PMT` Descriptor `0x87` on wall-clock schedule even while an unrated live game is still airing, whereas upstream `XDS 0x01:0x05` tracks the actual syndicated feed. On observed syndicated episodes, `XDS` drops `TV-G` to `None` within three seconds of entering a commercial break, yet break exit can lag by 15 to 20 seconds because of unrated sponsor bumpers and XDS repeat cadence. Brief rated network promos inside an ad pod can mimic a show return. Other affiliates or syndicators may behave differently altogether: emitting richer XDS classes, shifting AC-3 channel layouts or `dialnorm` at ad splices, populating CEA-708 `DefineWindow` coordinates cleanly, or falling back to transcoded EIA-608 rows.

Testing those questions against real broadcasts runs into a practical wall today. Archiving an unfiltered 19.39 Mbps 8VSB RF multiplex 24 hours a day takes roughly 209 GB per physical RF carrier per day, which turns a multi-week, multi-tower study into a multi-terabyte storage and scanning chore. Relying instead on single-program `.mpg` or `.ts` files saved by an existing DVR avoids that storage cost, but single-program streams strip `PID 0x1FFB` (`STT`, `TVCT`, `MGT`), `EIT`/`ETT` guide PIDs, and sibling subchannels, hiding how over-the-air schedules drift during live events.

Before `aircheck` commits to broadcast-truth classifiers, positioned caption pipelines, or DVR adapters, it needs an observation tool small enough to run continuously and faithful enough to settle empirical questions against weeks of real wire data.

## Guide-Level Explanation

The central idea behind this RFC is a strict boundary between **faithful, pixel-free wire observation** and **downstream interpretation**.

The collector's only job is to observe an ATSC 1.0 MPEG-TS stream faithfully and write down what the wire actually carried, without decoding video pixels, without decoding audio waveforms, and without guessing what a transition "means" for a DVR. Downstream components (such as an Accurate Recording state machine, a commercial-cut detector, or a positioned WebVTT/ASS exporter) consume the recorded corpus or subscribe to the same live event stream, keeping interpretation cleanly separated from acquisition.

To make historical corpora durable as `aircheck`'s parsers mature, the collector records **both typed decoded events and compact raw wire payloads**. A `PmtChanged` event carries decoded stream entries and `0x87` Content Advisory ratings alongside the raw PMT section bytes. A `Cea708Packet` event carries decoded `DefineWindow` coordinates alongside the reassembled raw DTVCC service block. An `XdsPacket` carries decoded US TV Parental Guidelines alongside the raw XDS payload bytes. High-frequency static tables and headers (`PAT`, `PMT`, PSIP carousels, `DTG1`, AC-3 headers) are emitted on state change rather than repeated every frame. When a future parser learns to decode an additional XDS class or CEA-708 pen attribute, we can replay months of archived corpora offline without re-tuning an antenna.

To see how this works in practice, let us follow one operator through two complementary workflows on virtual channel `2.1` (a local network affiliate carrying live sports, a syndicated `TV-G` quiz show, and local news): first ingesting a recorded file, and then capturing a live RF multiplex.

### Workflow 1: Ingesting an offline sports-padded recording

Suppose the operator already has a 75-minute single-program recording of virtual channel `2.1`, captured with heavy sports padding around an evening syndicated quiz show:

```sh
aircheck ingest ./sports-padded-episode.ts --out ./corpus/game-night
```

`aircheck` reads the 188-byte MPEG-TS packets sequentially and feeds them through its sans-I/O parser (`aircheck-wire`). Because this file came from a single-program DVR recording rather than a raw RF multiplex, `PID 0x1FFB` is absent. The collector records that fact honestly in the session manifest (`capture_scope = SingleProgram`) instead of inventing schedule or clock tables.

As the 75-minute timeline unfolds, the corpus captures the concrete divergence between station automation and the upstream program feed:

```text
pts=00:00:00.500  PmtChanged       prog=3  video=0x0031 audio=[0x0034(eng),0x0035(spa)] advisory=TV-G
pts=00:00:01.033  Ac3HeaderChanged pid=0x0034  acmod=5.1 dialnorm=-24
pts=00:00:01.200  Cea608Frame      mode=RollUp(3)  text="FREE THROW IS GOOD, 14 SECONDS LEFT"
pts=00:14:18.400  XdsPacket        class=0x01 type=0x05  rating=TV-G (raw=48 43)
pts=00:14:18.467  Ac3HeaderChanged pid=0x0034  acmod=2.0 dialnorm=-27
pts=00:14:19.100  Cea608Frame      mode=PopOn  pac=(row=2, col=4)  text="Welcome back to the game!"
pts=00:14:19.100  Cea708Packet     win=0 DefineWindow(anchor=TopCenter, v=12, h=105)
...
pts=00:21:04.200  XdsPacket        class=0x01 type=0x05  rating=None (raw=48 40)
pts=00:21:04.233  AfdChanged       pid=0x0031  afd=0x08 (16:9 full frame)
pts=00:23:32.800  XdsPacket        class=0x01 type=0x05  rating=TV-G (raw=48 43)
...
pts=00:44:12.000  PmtChanged       prog=3  advisory=None
pts=00:44:12.300  XdsPacket        class=0x01 type=0x05  rating=None (raw=48 40)
pts=00:44:13.050  Cea608Frame      mode=RollUp(2)  text="GOOD EVENING, TOP STORY TONIGHT"
```

Every piece of evidence needed to analyze that broadcast now sits in a few hundred kilobytes. In minutes 0 through 14, `PMT 0x87` already claims `TV-G` on wall-clock schedule, yet `XDS 0x01:0x05` never emits a rating, captions roll up in all-caps, and AC-3 runs in `5.1`. At minute 14, the video bus cuts to the syndicated quiz show: `XDS` immediately flips to `TV-G`, AC-3 shifts layout and `dialnorm`, EIA-608 switches to `PopOn` with upper-row `PAC` placement, and CEA-708 anchors window 0 clear of the lower-screen game board. Commercial breaks show `XDS` dropping promptly at break entry and lagging slightly on exit, recorded side by side with `DTG1` AFD and AC-3 headers so a future analyzer can test whether those signals close the lag. At minute 44, local news takes over for the remaining 31 minutes of pad.

Notice what `aircheck` did *not* emit: there is no `CommercialStart` or `ShowStarted` event in the corpus. The collector preserves the raw broadcast facts across the full file, allowing any number of future classifiers to run deterministically over the same timeline.

### Workflow 2: Capturing a live raw RF multiplex passively

Offline DVR recordings teach us what happens inside one program, but they cannot show us multiplex-level PSIP tables or sibling subchannels. To observe the full broadcast carrier, the operator points `aircheck` at a dual-tuner ATSC 1.0 network tuner during an evening prime window while the household's primary DVR is recording on tuner 0:

```sh
aircheck capture --tuner http://tuner.local --rf 24 --out ./corpus/rf24-prime
```

Before opening a stream, `aircheck` queries `http://tuner.local/discover.json` and `http://tuner.local/status.json` to inspect active tuner locks without disturbing tuner 0. Finding tuner 1 idle (and permitted by the configured tuner-reserve policy), it opens the unfiltered RF multiplex stream at `http://tuner.local:5004/auto/ch24` and feeds the ~19.39 Mbps stream into the exact same `aircheck-wire` parser used for offline files.

Because the raw RF multiplex carries `PID 0x1FFB` and every virtual channel riding on RF 24 (`2.1`, `2.2`, `2.3`, and any channel-sharing partner station), the corpus now records several signals invisible to single-program recordings:

- **Broadcast wall clock (`PsipStt`):** GPS epoch seconds and `gps_utc_offset` anchor stream `PCR`/`PTS` clocks directly to broadcast UTC, alongside the host's own arrival clock.
- **Channel and guide maps (`PsipTvctChanged`, `PsipMgtChanged`):** maps every virtual channel (`2.1`, `2.2`, ...) to its `program_number`, `source_id`, and `EIT`/`ETT` PIDs.
- **Live schedule snapshots (`PsipEitChanged`, `PsipEttChanged`):** captures every change to over-the-air program titles, start times, minute-accurate runtimes, per-event `0x87` ratings, and descriptions as stations update (or fail to update) their guide tables during a live sports overrun.
- **Per-program in-band streams:** tracks `PMT`, `XDS`, EIA-608, CEA-708, `DTG1`, and AC-3 headers across all subchannels on the carrier simultaneously, still discarding all video and audio payloads immediately after header inspection.

### Tricky edge case: MPEG-2 B-frame reordering and duplicate 608 controls

Even without decoding video pixels, extracting clean captions and `XDS` from an MPEG-2 video stream requires respecting MPEG-2 picture ordering. On the wire, MPEG-2 packets arrive in **decode order**, not **display order**. A typical four-picture span inside a Group of Pictures (`00 00 01 B8`) arrives with Picture Start (`00 00 01 00`) `temporal_reference` values out of sequence:

```text
Wire decode order:   I(ref=0)  ->  P(ref=3)  ->  B(ref=1)  ->  B(ref=2)
Display order:       I(ref=0)  ->  B(ref=1)  ->  B(ref=2)  ->  P(ref=3)
```

ATSC A/53 `GA94` user data (`00 00 01 B2 47 41 39 34 03`) rides inside each picture's header. If a parser feeds `cc_data` triplets directly into an EIA-608 or CEA-708 decoder in wire arrival order, the triplets attached to `P(ref=3)` arrive two frames ahead of `B(ref=1)` and `B(ref=2)`. Words scramble, `PAC` positioning codes land on the wrong lines, and multi-packet `XDS` checksums fail silently.

`aircheck-wire` therefore buffers extracted `GA94` triplets and `DTG1` payloads per picture inside the active GOP, sorts them by the 10-bit `temporal_reference` when the GOP closes, and only then feeds display-ordered triplets to the EIA-608, XDS, and CEA-708 decoders. Inside the EIA-608 decoder, it also enforces two wire hygiene rules from the baseline: whenever `(b1 & 0x7F) < 0x20`, the pair `(b1, b2)` is a two-byte control code whose second byte must never be emitted as printable text, and consecutive identical control pairs (transmitted back-to-back by broadcasters for analog-era error resilience) are deduplicated so a single `Resume Caption Loading` (`0x14 0x20`) or `PAC` never appears twice.

### Failure mode: RF signal drops and tuner contention

Over-the-air broadcasts and shared household tuners are messy environments. Heavy weather can corrupt 8VSB symbols mid-sentence, and a household's primary DVR always outranks passive metadata collection. The collector's rule in both situations is to **record uncertainty honestly rather than fabricate continuity**.

When transport packets drop on a weak RF carrier, `aircheck-wire` detects the jump in the 4-bit MPEG-TS continuity counter (or a set `transport_error_indicator` flag). Rather than stitching truncated PES or `XDS` bytes across the gap, it discards in-flight partial assemblies for the affected PID, emits an explicit `Discontinuity` event recording the PID, expected vs. observed counter, and current tuner RF metrics, and resumes cleanly at the next valid payload-unit start or GOP boundary.

When tuner contention occurs, `aircheck` acts as a polite guest. It polls `/status.json` while capturing; if configured to preserve a free tuner reserve (for example, keeping one tuner free for spontaneous DVR recordings) and the primary DVR claims an idle tuner, `aircheck` immediately closes its stream, writes a `SessionEnded` event with reason `YieldedToPrimaryDvr`, and backs off until the reserve is available again. Likewise, if the tuner closes the stream, returns HTTP `503`, or signals an unexpected channel preemption, `aircheck` terminates the session cleanly with an explicit reason (`StreamInterrupted` or `TunerPreempted`) rather than hanging or hammering the tuner in a tight retry loop. Any downstream analyzer reading that corpus sees a crisp gap bounded by `SessionEnded` and the next `SessionStarted`, never mistaking an unobserved five-minute pause for an unchanged broadcast state.

## Reference-Level Explanation

### Workspace and crate architecture

`aircheck` is organized as a Rust 2024 workspace (`resolver = "3"`) split into four focused crates that enforce the separation between pure wire decoding, corpus persistence, network-tuner I/O, and the CLI:

| Crate | Responsibility | I/O Boundary |
|---|---|---|
| `aircheck-wire` | Sans-I/O MPEG-TS demuxer, PAT/PMT/PSIP section reassembly, MPEG-2 start-code scanner and GOP reorderer, EIA-608/XDS/CEA-708 decoders, `DTG1` and AC-3 header parsers | Pure sans-I/O (`&[u8]` chunks in, `WireEvent` values out); zero network, disk, or async runtime dependencies |
| `aircheck-corpus` | Session manifest, `CorpusEvent` envelope, on-change deduplication and heartbeat tracking, storage writer/reader, and offline raw-payload replay hooks | Filesystem / stream serialization |
| `aircheck-tuner` | HDHomeRun HTTP discovery (`/discover.json`, `/status.json`, `/lineup.json`), polite acquisition and yield loop, live HTTP MPEG-TS transport, and a trait seam for future native port `65001` control | Async HTTP / TCP client |
| `aircheck-cli` | Thin `aircheck` binary exposing `ingest` and `capture` subcommands, signal handling, and structured logging | CLI process boundary |

Keeping `aircheck-wire` completely sans-I/O guarantees that offline file ingestion, live network-tuner streams, regression tests over small binary fixtures, and fuzz targets all execute the exact same state machine.

### Dual ingestion sources and CLI contract

Both ingestion modes construct a session manifest and feed 188-byte transport packets into the same `aircheck-wire` demuxer.

#### Offline ingestion

`aircheck ingest <source> --out <corpus>` reads from a local MPEG-TS file (`.ts`, `.mpg`) or an HTTP URL pointing to an archived recording. If a recording begins mid-packet, the reader scans forward for three consecutive `0x47` sync bytes spaced 188 bytes apart before feeding packets to the parser. The session manifest records `source_kind = OfflineFile`, the source filename or sanitized identifier, file size, and inferred `capture_scope` (`SingleProgram` when `PID 0x1FFB` is absent and `PAT` advertises one program, or `Multiplex` otherwise).

#### Live passive capture

`aircheck capture --tuner <base-url> (--rf <rf> | --channel <major.minor>) --out <corpus>` targets an ATSC 1.0 network tuner. Passing `--rf <rf>` opens `<stream-base>/auto/ch<rf>` (defaulting to port `5004` on the tuner host unless overridden by discovery metadata) to capture the full unfiltered RF multiplex, including `PID 0x1FFB` and all subchannels. Passing `--channel <major.minor>` opens `<stream-base>/auto/v<major>.<minor>` for filtered single-program observation when bandwidth or comparison testing warrants it.

Status and discovery requests (`GET /discover.json`, `GET /status.json`, `GET /lineup.json`) target `<base-url>` (port `80` on HDHomeRun devices) and never alter active tuner state. Optional flags `--duration <time>`, `--min-free-tuners <n>`, and `--status-interval <seconds>` bound unattended captures and tune politeness thresholds.

### Time model and event envelope

Every record written to a corpus shares a uniform envelope that preserves raw observation time independently of broadcast clocks:

```rust
pub struct CorpusRecord {
    pub session_id: SessionId,
    pub seq: u64,
    pub observed_at_utc_ms: Option<i64>, // Present on live captures; None on offline files
    pub byte_offset: u64,                // Cumulative MPEG-TS byte offset within the session
    pub stream_time: StreamTime,         // Latest per-program PCR and/or PES PTS (90 kHz ticks)
    pub stt_utc_ms: Option<i64>,         // Latest broadcast PSIP STT anchor (GPS - gps_utc_offset)
    pub program: Option<u16>,            // MPEG program_number when program-scoped
    pub pid: Option<u16>,                // 13-bit transport PID when PID-scoped
    pub event: CorpusEvent,
}
```

Separating `observed_at_utc_ms`, `stream_time` (`pcr_90khz` / `pts_90khz`), and `stt_utc_ms` is deliberate. Broadcast clocks can skew relative to NTP, offline recordings have no live arrival wall clock, and 33-bit MPEG-TS `PTS` values wrap roughly every 26.5 hours. Recording each clock domain without mutating or conflating them lets downstream tools compute exact offsets, detect clock jumps, and align offline recordings with live captures cleanly.

### Event taxonomy and raw-plus-typed preservation

Each `CorpusEvent` variant pairs typed fields decoded by the current parser with compact raw wire bytes (hex- or base64-encoded in text formats, or byte blobs in binary formats) so future parser versions can re-decode historical sessions offline.

| Event Variant | Wire Source | Typed Fields | Raw Payload Retained | Emission Policy |
|---|---|---|---|---|
| `SessionStarted` | Collector / `/discover.json` | `source_kind`, `capture_scope`, `rf_channel`, `virtual_channel`, schema version, parser version | None (metadata only) | Once at session open |
| `SessionEnded` | Collector | `reason` (`Eof`, `DurationReached`, `YieldedToPrimaryDvr`, `StreamInterrupted`, `TunerPreempted`, `SignalShutdown`), packet/event counters | None | Once at session close |
| `Discontinuity` | MPEG-TS header / decoder | `kind` (`ContinuityGap`, `TransportError`, `Cea708SequenceGap`, `GopBufferOverflow`), `expected`, `observed`, dropped-state summary | None | Every detected gap or reset |
| `PatChanged` | `PID 0x0000` (`table_id 0x00`) | `transport_stream_id`, `version_number`, map of `program_number -> pmt_pid` | Complete PSI section | On first sight and on version/payload change |
| `PmtChanged` | Program `PMT` PID (`table_id 0x02`) | `program_number`, `pcr_pid`, elementary streams (`pid`, `stream_type`, ISO-639 `lang`), decoded `0x87` Content Advisory ratings | Complete PSI section | On first sight and on version/payload change |
| `PsipStt` | `PID 0x1FFB` (`table_id 0xCD`) | `system_time_gps`, `gps_utc_offset`, `ds_status`, derived `utc_ms` | Complete PSIP section | On session start, on clock jump/offset change, and on periodic anchor interval |
| `PsipTvctChanged` | `PID 0x1FFB` (`table_id 0xC8`) | Virtual channels (`major`, `minor`, `short_name`, `program_number`, `source_id`, `modulation_mode`, `hidden`) | Complete PSIP section | On first sight and on version/payload change |
| `PsipMgtChanged` | `PID 0x1FFB` (`table_id 0xC7`) | Table-type to PID mappings (`EIT-k`, `ETT-k`, versions) | Complete PSIP section | On first sight and on version/payload change |
| `PsipEitChanged` | `MGT`-mapped `EIT-k` (`0xCB`) | `source_id`, `event_id`, `start_time_gps`, `length_seconds`, title MSS text, per-event `0x87` ratings | Complete PSIP section | Deduplicated per `(table_id, source_id, section_number)` on version/content change |
| `PsipEttChanged` | `MGT`-mapped `ETT-k` (`0xCC`) | `etm_id`, decoded MSS extended text | Complete PSIP section | Deduplicated per `(etm_id)` on version/content change |
| `Scte35Section` | `stream_type 0x86` (`CUEI`) | `splice_command_type`, `pts_adjustment`, splice event ID (when present) | Complete splice info section | Every non-duplicate section (if any station emits `0x86`) |
| `XdsPacket` | `GA94` `cc_type == 1` | `class`, `packet_type`, `checksum_valid`, typed decode (US TV rating `0x01:0x05`, program/network IDs when known) | Complete XDS payload bytes (excluding parity bits) | On state change per `(program, class, packet_type)` plus periodic heartbeat |
| `Cea608Frame` | `GA94` `cc_type == 0` | Display-ordered caption operations: mode (`PopOn`, `RollUp(n)`, `PaintOn`), `PAC` (`row`, `indent`, `style`), `TabOffset`, control ops (`EDM`, `EOC`, `CR`), decoded UTF-8 text | Deduplicated 2-byte `(b1, b2)` pairs for the picture/frame | Every picture carrying non-empty decoded ops or raw non-null pairs |
| `Cea708Packet` | `GA94` `cc_type == 2, 3` | Reassembled DTVCC `sequence_number`, per-service blocks, decoded `DefineWindow` (`0x98..0x9F` window ID, anchor ID, anchor V/H, row/col counts, visibility), text and window switches | Complete reassembled DTVCC service block bytes | Every complete non-empty DTVCC packet |
| `AfdChanged` | MPEG-2 `DTG1` (`00 00 01 B2 44 54 47 31`) | `active_format_flag`, 4-bit `active_format` code | Raw `DTG1` user-data payload | On first sight and on change per video PID |
| `Ac3HeaderChanged` | `stream_type 0x81` (`0x0B 0x77`) | `fscod`, `frmsizecod`, `bsid`, `bsmod`, `acmod`, `lfeon`, `dialnorm` | First 12 bytes of the AC-3 syncframe | On first sight and on metadata change per audio PID |
| `TunerTelemetry` | Tuner `/status.json` | `signal_strength`, `signal_quality`, `symbol_quality`, tuner lock summary | Raw JSON status object for the active tuner | Periodic interval during live capture and on discontinuity |

Elementary streams carrying non-MPEG-2 video (such as H.264/AVC `stream_type 0x1B` on secondary subchannels) are still recorded in `PmtChanged`, while video-payload extraction for `0x1B` is skipped cleanly in RFC 0001 and tracked as an explicit future extension. MPEG-2 video slice data (`00 00 01 01` through `00 00 01 AF`) and AC-3 audio frame payloads beyond the 12-byte syncframe header are never retained in memory or written to disk.

### Wire-parsing invariants

`aircheck-wire` enforces five non-negotiable invariants derived from ISO/IEC 13818-1, ATSC A/53, ATSC A/65, and EIA-608/CEA-708.

#### Transport framing and continuity tracking

Every packet must begin with sync byte `0x47`. Per-PID 4-bit continuity counters increment only when the packet carries a payload (`adaptation_field_control & 0x01 != 0`); adaptation-only packets and single duplicate packets with identical payload do not count as gaps. When `transport_error_indicator` is set or an unexpected counter jump occurs, the demuxer emits `Discontinuity` and resets any partially assembled PSI/PSIP section, PES packet, XDS packet, or GOP reorder buffer bound to that PID.

#### PSI/PSIP CRC verification and section deduplication

Every reassembled `PAT`, `PMT`, `STT`, `TVCT`, `MGT`, `EIT`, `ETT`, and `SCTE-35` section must pass its MPEG-2 CRC-32 check before decoding or emission. Failed CRCs increment a session corruption counter and emit a `Discontinuity` marker rather than corrupting state tables. Valid sections are deduplicated against the last emitted payload for their logical key so carousel repeats do not bloat the corpus.

#### MPEG-2 GOP picture reordering

For each MPEG-2 video PID (`stream_type 0x02`), the PES payload scanner extracts start codes across packet boundaries: Sequence Header (`00 00 01 B3`), GOP Header (`00 00 01 B8`), Picture Start (`00 00 01 00`, reading the 10-bit `temporal_reference` and 3-bit `picture_coding_type`), and User Data (`00 00 01 B2`). `GA94` (`47 41 39 34 03`) triplets and `DTG1` (`44 54 47 31`) payloads attach to the current picture. Buffered pictures are sorted by ascending `temporal_reference` and flushed whenever the next GOP header, Sequence Header, `temporal_reference` wrap, transport discontinuity, or safety buffer cap arrives.

#### EIA-608 control-pair and XDS validation

Valid `cc_type == 0` and `cc_type == 1` triplets (`(marker & 0x04) != 0`) have their odd parity bit stripped (`b & 0x7F`). On Field 1 (`cc_type == 0`), any pair with `b1 < 0x20` is decoded exclusively as a two-byte control code, never leaking `b2` into caption text, and consecutive identical control pairs are collapsed to one event. On Field 2 (`cc_type == 1`), `XDS` packets begin on `b1 ∈ 0x01..0x0E`, accumulate informational bytes (pausing cleanly if interrupted by another XDS class or Field 1 switching, and resuming on continuation classes `0x02`, `0x04`, etc.), and finalize on `b1 == 0x0F` with checksum byte `b2`. Checksum validation (`(sum_of_bytes + b2) & 0x7F == 0`) runs before updating state; invalid checksums are flagged rather than treated as genuine rating transitions.

#### CEA-708 DTVCC packet reassembly

Display-ordered `cc_type == 3` (DTVCC packet start) and `cc_type == 2` (continuation data) pairs reassemble variable-length DTVCC packets according to the 2-bit `sequence_number` and 6-bit `packet_size_code`. If a new packet start arrives before the previous packet reaches its declared byte length, or if `sequence_number` skips, the decoder drops the incomplete packet, emits a `Discontinuity`, and starts fresh on the new packet.

### Polite secondary-tuner contract

Live capture is designed to coexist peacefully with an existing household DVR sharing the same network tuner.

Before tuning, `aircheck-tuner` inspects `/status.json` over read-only HTTP to determine total tuner count and currently active streams. It never issues native port `65001` `lockkey` acquisitions that would prevent other LAN clients from managing tuners.

The `--min-free-tuners` option specifies how many tuners must remain free *in addition* to `aircheck`'s own capture stream. When `--min-free-tuners 1` is configured on a dual-tuner device, `aircheck` captures only while both tuners are otherwise idle. As soon as periodic `/status.json` polling observes the primary DVR claiming the other tuner, `aircheck` closes its capture stream immediately, records `SessionEnded { reason: YieldedToPrimaryDvr }`, and enters jittered exponential backoff (capped at 60 seconds) until the reserve is restored.

On SiliconDust HDHomeRun tuners, an active HTTP `/auto/ch<rf>` stream holds an internal `http` lock until closed. If an operator explicitly runs with `--min-free-tuners 0` on a dual-tuner device while the primary DVR already holds tuner 0, a second simultaneous HTTP request from the primary DVR would receive `503 Service Unavailable` unless `aircheck` stops beforehand. Accordingly, `--min-free-tuners 0` is paired with bounded capture windows (`--duration`) and clean shutdown signals (`SIGINT`/`SIGTERM`), and the tradeoff between HTTP `/auto/` locking and unlocked native port `65001` streaming is tracked directly in `Unresolved Questions`. On HTTP `503`, connection reset, or tuner unavailability, `aircheck` records the discontinuity or session end and backs off cleanly rather than flooding the tuner with rapid retries.

### Explicit non-goals

RFC 0001 deliberately excludes downstream interpretation and DVR mutation so the collector remains small, neutral, and trustworthy. Broadcast-truth classification (identifying live sports overruns, local news preemptions, or commercial boundaries), EDL or commercial-marker generation, positioned WebVTT/ASS subtitle rendering, MPEG-2 video macroblock or DC-coefficient decoding, transparent HDHomeRun proxying, and encrypted ATSC 3.0 DRM streams are all out of scope here. Those capabilities live in Stage 0 proposals under [`docs/rfcs/ideas/`](README.md) and will be promoted once real corpora ground their designs.

## Drawbacks

Building the corpus collector before any user-facing DVR feature introduces a deliberate delay before the household sees direct payoff. Operators will run `aircheck` for days or weeks collecting metadata before the project can turn those findings into commercial-skip markers or overrun-resilient recordings.

Writing and maintaining a pure Rust wire parser for MPEG-TS, PSIP, MPEG-2 picture headers, EIA-608/XDS, CEA-708, `DTG1`, and AC-3 headers is also real engineering surface. Broadcast encoders in the wild violate specifications in subtle ways (missing GOP headers, quirky XDS continuation packets, unexpected descriptor tags), and `aircheck-wire` will absorb those quirks directly instead of delegating them to `ffmpeg`. Retaining compact raw payloads inside every corpus mitigates the risk of early parser bugs by making offline re-decoding cheap, though it adds modest schema and serialization complexity.

Live full-multiplex capture over HTTP `/auto/ch<rf>` carries a LAN bandwidth cost even though disk usage is tiny. Pulling an unfiltered ~19.39 Mbps transport stream to discard ~99% of its bytes in Rust is trivial over wired gigabit Ethernet, yet can crowd a marginal Wi-Fi bridge if left running continuously without hardware PID filtering.

Finally, a pixel-free corpus cannot prove visual ground truth on its own. When a surprising signal pattern shows up in the metadata (for example, an `XDS` flip 18 seconds after a break ends), verifying what actually appeared on screen at that second still requires cross-checking a short paired recording during initial calibration.

## Rationale and Alternatives

### Alternative 1: Archive raw `.ts`/`.mpg` recordings on a NAS and inspect on demand

The strongest alternative is not to invent a metadata corpus format at all, and instead archive raw transport streams on a local NAS so any future script can inspect whatever signal it wants. That approach has a genuine upside: preserving every video macroblock and audio sample guarantees nothing is ever thrown away, making visual inspection, logo detection, and audio fingerprinting available retroactively on the exact same files.

Two concrete forces tip away from raw archiving as the primary corpus strategy. First, scale: an unfiltered 19.39 Mbps ATSC 1.0 RF multiplex consumes roughly 209 GB per day for a single RF carrier. Capturing four major network RF towers for two weeks would require nearly 12 TB of raw transport streams, and scanning terabytes of video payload every time we tweak a state machine slows empirical iteration to a crawl. Second, the cheaper compromise of inspecting existing single-program DVR recordings loses multiplex-level truth altogether, because filtered `.mpg`/`.ts` files strip `PID 0x1FFB`, `EIT`/`ETT` guide tables, and sibling subchannels. Keeping a few targeted raw `.ts` clips for visual calibration while archiving weeks of 2–5 MB/day pixel-free corpora gives us the iteration speed and multi-tower breadth raw storage cannot match.

### Alternative 2: Wrap `ffmpeg`/`ffprobe` and `CCExtractor` in scripts

Another natural path is to glue together mature C tools (`ffmpeg`, `ffprobe`, `CCExtractor`, or `tsduck` CLI invocations) with Python scripts and log their output to disk. The upside here is immediate velocity: those tools have survived decades of eccentric broadcast encoders and already handle MPEG-TS demuxing and closed captions.

In practice, wrapping existing tools breaks down at the exact wire boundary `aircheck` needs to study. `ffprobe` and `ffmpeg` normalize streams for playback and transcoding rather than exposing time-correlated `PMT 0x87` transitions alongside Field 2 `XDS 0x01:0x05` flips, raw CEA-708 `DefineWindow` anchor grids, and `EIT`/`ETT` carousel changes on a shared timeline. `CCExtractor` focuses on producing finished subtitle files, frequently flattening or discarding exact CEA-708 window coordinates and raw service blocks. Worse, subprocess wrappers leave the project with brittle text-scraping glue rather than a reusable, sans-I/O Rust wire library that future live `aircheck` services (such as a real-time Accurate Recording monitor or transparent tuner proxy) can embed directly in-process.

### Alternative 3: Skip corpus collection and build the Accurate Recording / commercial-skip daemon directly

It is tempting to skip the collector entirely and start writing a commercial-skip or overrun-extension daemon right away. Doing so promises immediate household utility without designing a corpus format or waiting weeks for recordings to accumulate.

Our own early spot-check experience shows why that shortcut is expensive. One untested assumption about where a target show sits inside a padded file already broke on the second real recording. Building heuristics directly against live broadcasts would hardcode single-station guesses about `XDS` break-exit lag, rated promos inside commercial pods, AC-3 channel shifts, and station-specific `PMT 0x87` timing, with no repeatable regression dataset to check whether fixing one affiliate breaks another. Separating observation from interpretation lets every future heuristic ship with deterministic tests replayed against real multi-station broadcast timelines.

### Impact of doing nothing

Without a lightweight, replayable metadata corpus, every downstream proposal in [`docs/rfcs/ideas/`](README.md) remains speculative. We would either remain stuck in anecdotes from manual spot checks or commit to heavyweight video-decoding workarounds that ignore the broadcast truth already sitting unencrypted on the wire.

## Prior Art

Broadcast engineering already has mature inspection toolkits, most notably `TSDuck` and `DVB Inspector`. `TSDuck` in particular demonstrates the value of a clean streaming packet pipeline over live network tuners (including HDHomeRun hardware), modular PID filtering, and structured PSI/PSIP table inspection. `aircheck` shares that streaming mindset, but narrows its focus sharply: rather than acting as a general-purpose broadcast lab swiss-army knife with verbose XML/JSON table dumps, it builds a compact, display-reordered corpus combining multiplex PSIP with in-band `GA94` EIA-608/XDS/CEA-708 geometry, `DTG1` AFD, and AC-3 headers inside a typed Rust library.

On the captioning side, `CCExtractor` and `libzvbi` established the practical wire-parsing discipline that makes ATSC 1.0 closed captions reliable in the real world, including MPEG-2 GOP `temporal_reference` reordering, duplicate EIA-608 control-pair suppression, and defensive `XDS` checksum validation. `aircheck-wire` draws directly on those hard-won invariants while preserving raw wire payloads and full CEA-708 window coordinates instead of projecting straight down to flat `SRT` text.

Finally, European DVR ecosystems (such as MythTV and Tvheadend using DVB `EITp/f` Running Status) show how transformative reliable broadcast-truth triggers are once an open DVR ecosystem can trust them. Because North American ATSC 1.0 spreads equivalent truth across several weaker signals rather than one standardized running-status flag, `aircheck` begins with disciplined empirical observation before synthesizing an ATSC 1.0 equivalent.

## Unresolved Questions

### Before Stage 2 (Load-Bearing Design Decisions)

#### Canonical corpus storage format

The choice of on-disk format shapes crash resilience during long unattended captures, schema evolution as new wire signals are decoded, and how easily both Rust code and ad-hoc analysis tools can query multi-week corpora. Three candidate layouts stand out:

1. **Append-only compressed JSONL (`.jsonl.zst` with zstd seekable frames or per-hour/per-session segments):** trivial streaming writes, resilient to mid-capture power loss when flushed at frame boundaries, directly inspectable with `jq` and DuckDB, and forgiving of additive event fields, at the cost of linear scans unless segmented or indexed.
2. **SQLite database (`.sqlite` in WAL mode):** single-file storage with atomic commits and instant indexed range queries across PIDs, virtual channels, and timestamps, at the cost of heavier schema migrations and less convenient streaming diffs or raw line inspection.
3. **Compressed JSONL as the canonical append-only log, with an optional rebuildable SQLite query index:** treats the append-only event log (plus a small `session.json` manifest) as ground truth and lets analysis commands materialize a derived SQLite database whenever indexed joins are needed.

We should settle which of these three is the canonical on-disk contract before Stage 2 implementation begins.

#### Live tuner acquisition: HTTP full-mux vs. native port `65001` PID filtering

Stage 2 needs to decide whether live capture starts exclusively with HDHomeRun's HTTP `/auto/ch<rf>` endpoint or also implements SiliconDust's native TCP/UDP port `65001` control protocol early. HTTP `/auto/ch<rf>` is simple, requires zero custom binary protocol code, and lets Rust inspect every PID on the multiplex before discarding video and audio payloads. However, it pulls the full ~19.39 Mbps transport stream across the LAN (a meaningful burden over Wi-Fi bridges) and holds an internal `http` lock that prevents a household's primary DVR from preempting the tuner if `--min-free-tuners 0` is used.

Implementing native port `65001` control exposes two separate advantages and one important ATSC 1.0 boundary. First, it provides native demodulator error counters via `/tunerN/debug` and allows unlocked UDP/RTP streaming that a primary DVR can preempt cleanly without hitting HTTP `503`. Second, hardware PID filtering (`/tunerN/filter`) can trim LAN traffic selectively, though the savings depend on which signals a session needs: filtering down to `PAT`, `PMT`, `PSIP`, `EIT`/`ETT`, and audio PIDs cuts bandwidth to roughly 1 Mbps, but drops `GA94` (`XDS`, EIA-608, CEA-708) and `DTG1` because those ride inside MPEG-2 video PIDs. Filtering to one target subchannel's video and audio PIDs plus `PID 0x1FFB` and guide PIDs preserves both PSIP and `GA94` for that channel while dropping sibling subchannels and `0x1FFF` null packets, whereas full-carrier `GA94` collection still requires receiving every active video PID. We need to decide whether port `65001` belongs in Stage 2 or waits for a follow-up increment once HTTP capture is running.

#### Optional external EPG snapshot ingestion

OTA PSIP `EIT`/`ETT` tables give accurate local start times and runtimes but generally omit `Season`/`Episode` identifiers and `New` vs. rerun tags that cloud EPG feeds (such as XMLTV exports) provide. We need to decide whether RFC 0001 should accept an optional periodic EPG snapshot (for example, an XMLTV file or generic JSON sidecar recorded as `ExternalEpgSnapshot` events inside the same corpus timeline) so OTA PSIP vs. cloud EPG drift can be analyzed in one self-contained archive, or keep external guide data strictly outside the collector and correlate externally by UTC timestamp and virtual channel.

### During Stage 2 (Implementation Details)

#### GOP reorder buffer cap under severe RF corruption

Under weak RF reception, dropped packets can erase MPEG-2 GOP (`00 00 01 B8`) and Sequence (`00 00 01 B3`) headers, leaving the picture reorder buffer open indefinitely if it waits solely for the next header. Stage 2 implementation should settle the exact upper bound on buffered pictures per video PID (for example, flushing and emitting a `Discontinuity` if more than 64 pictures accumulate without a header or `temporal_reference` reset) so memory and latency stay strictly bounded without clipping valid long GOPs.

#### Deduplication and heartbeat cadence for steady-state signals

Emitting `XDS`, `PMT 0x87`, `DTG1`, and AC-3 headers strictly on state change keeps corpora tiny, yet makes it hard to distinguish "the station stopped transmitting `XDS` altogether" from "the rating stayed `TV-G` for 25 minutes." Stage 2 should pick concrete heartbeat or absence-timeout intervals per signal family (for instance, emitting a lightweight presence/staleness marker if an active `XDS` stream goes silent for N seconds, and anchoring `PsipStt` periodically) so downstream analyzers can tell unchanged state from signal loss without bloating daily storage.

### In Stage 3 (Real-Use Observation)

#### Multi-tower and multi-market signal survey

Once RFC 0001 is capturing real broadcasts, we need multi-week observations across multiple physical RF towers, network affiliates, and independent subchannels to measure how broadly our initial single-affiliate baseline holds: which stations emit additional `XDS` classes (program name, time-in-show, network ID) or unexpected `SCTE-35` cues, how consistently `PMT 0x87` tracks schedules, and what share of broadcasts deliver true CEA-708 `DefineWindow` geometry versus transcoded EIA-608 rows.

#### Closing commercial break-exit lag without video decode

Real corpus timelines will test whether combining AC-3 `acmod`/`dialnorm` changes, `DTG1` AFD transitions, or caption-mode switches reliably closes the observed 15 to 20 second `XDS` commercial break-exit lag across different networks and syndicators without decoding MPEG-2 video macroblocks.

#### Whether DC-coefficient-only I-frame brightness peeking is ever needed

RFC 0001 intentionally stops before MPEG-2 slice decoding. Only after analyzing multi-week pixel-free corpora can we judge whether non-visual headers are accurate enough on their own, or whether a narrow future extension reading only MPEG-2 I-frame DC brightness coefficients (still far cheaper than full decode) is warranted to snap black-frame commercial exits.

## Future Possibilities

Once RFC 0001 has produced real multi-week corpora, three Stage 0 ideas in this repository are natural next candidates for Stage 1 promotion:

- [Broadcast Truth Signals & Accurate Recording](ideas/broadcast-truth-signals.md) will build a streaming broadcast-state classifier directly on top of `aircheck-wire`'s event stream, fusing PSIP/EPG priors with `XDS`, caption mode and geometry, and AC-3 transitions.
- [Positioned Caption Pipeline](ideas/positioned-caption-pipeline.md) will replay archived `Cea708Packet` and `Cea608Frame` records to design a lossless positioned subtitle renderer targeting WebVTT, ASS/SSA, and TV player overlays.
- [DVR & Media-Server Drop-In Adapters](ideas/dvr-drop-in-adapters.md) will explore lightweight integrations with existing household DVRs, including a transparent HDHomeRun proxy that observes the live RF multiplex on the exact physical tuner the primary DVR already holds, eliminating secondary-tuner contention altogether.

Within the collector itself, two wire-level extensions fit cleanly into `aircheck-wire` once needed: extracting `GA94` captions from H.264/AVC (`stream_type 0x1B`) SEI NAL units for MPEG-4 subchannels sharing ATSC 1.0 carriers, and extending the acquisition layer to unencrypted ATSC 3.0 broadcasts if clear terrestrial deployments stabilize.

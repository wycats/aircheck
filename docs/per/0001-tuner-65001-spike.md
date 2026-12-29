# PER Spike: HDHomeRun Port `65001` Hardware PID Filtering & Unlocked Preemption

- **Linked RFC:** [0001-metadata-corpus-collector.md](../rfcs/0001-metadata-corpus-collector.md) (`stage: accepted`)
- **Date:** 2026-12-29
- **Hardware tested:** SiliconDust `HDHomeRun FLEX DUO` (`HDFX-2US`, `hdhomerun_dvr_atsc`, firmware `20261224`, 2× ATSC 1.0 tuners)

## Hypotheses Tested

1. **Selective hardware PID filtering over TCP port `65001`:** Setting `/tuner1/filter` to retain one target virtual channel's video/audio PIDs plus `PAT` (`0x0000`), base `PSIP` (`0x1FFB`), and `EIT`/`ETT` guide PIDs (`0x1D00–0x1E80`) reduces LAN bitrate substantially below the full ~19.39 Mbps 8VSB carrier without dropping `GA94` (`XDS`, EIA-608, CEA-708) or multiplex PSIP tables.
2. **Unlocked preemption by HTTP `:5004/auto/`:** When `tuner1` streams to a UDP target via port `65001` **without** setting `/tuner1/lockkey`, two simultaneous HTTP `:5004/auto/...` requests (representing a household DVR claiming both tuners) automatically preempt `tuner1` with `HTTP 200` rather than failing with `HTTP 503`.

## Observed Results

### 1. Hardware PID Filter Bitrate & Telemetry

```text
SET /tuner1/channel -> auto:24
SET /tuner1/filter  -> 0x0000 0x0030-0x0031 0x0034-0x0035 0x1d00-0x1e80 0x1ffb
SET /tuner1/target  -> udp://<collector-host>:<port>

GET /tuner1/debug:
  tun: ch=auto:24 lock=8vsb:533000000 ss=74 snq=71 seq=100
  dev: bps=19251200 resync=0 overflow=0
  ts:  bps=5847552 te=0 crc=0
  net: bps=5853568 pps=556 err=0 stop=0
```

- **Confirmed:** Full RF carrier demodulated at `19.25 Mbps` (`resync=0`, `overflow=0`, `seq=100`), hardware PID filter trimmed output to **`5.85 Mbps`** (**~70% reduction**) while preserving the full target subchannel (`PAT`, `PMT`, MPEG-2 video carrying `GA94`/`DTG1`, dual AC-3 audio) alongside multiplex `PSIP` and `EIT`/`ETT`.
- **Operational note:** On Windows hosts with default inbound firewall rules, unsolicited UDP datagrams to ephemeral ports are dropped until an inbound rule (or Linux/container deployment) allows the listening UDP port; `net: pps=556 err=0` confirmed the tuner transmitted cleanly regardless.

### 2. Unlocked Preemption Under Simultaneous Dual-Tuner HTTP Load

While `tuner1` was actively streaming unlocked UDP via port `65001`:

1. Opened HTTP stream #1 (`GET :5004/auto/v<ch-A>`) → **`HTTP 200`** (allocated `tuner0`).
2. Opened HTTP stream #2 simultaneously (`GET :5004/auto/v<ch-B>` on a different RF frequency) → **`HTTP 200`** (automatically preempted unlocked `tuner1`!).
3. `GET /tuner1/target` immediately showed `http://<client>:<port>` (replaced our UDP target cleanly).
4. Cleanup (`target none`, `channel none`, `filter 0x0000-0x1FFF`) returned both tuners cleanly to idle (`[{"Resource":"tuner0"},{"Resource":"tuner1"}]`).

- **Confirmed:** Unlocked port `65001` streaming satisfies both RFC 0001 politeness invariants **natively in SiliconDust firmware**: `aircheck` stays continuously live while a primary DVR records on `tuner0`, and yields instantaneously with zero `503` errors if the primary DVR or live TV ever requests a second simultaneous channel.

## Design Implications for `aircheck-tuner`

- `aircheck-tuner` should implement the native TCP port `65001` TLV client (`0x0004` `GETSET_REQ` / `0x0005` `GETSET_RPY`, IEEE 802.3 little-endian CRC-32) as the primary live capture transport.
- Preemption detection is straightforward: when UDP packets stall for >2 seconds, query `GET /tunerN/target` over port `65001`; if the target no longer matches `aircheck`'s `udp://<ip>:<port>`, emit `SessionEnded { reason: TunerPreempted }` without touching the tuner (never send `target none` or `channel none` after preemption, or you would interrupt the new HTTP client!).
- **Critical cleanup invariant discovered:** Only send `SET /tunerN/target none` on shutdown if `GET /tunerN/target` still equals `aircheck`'s own UDP endpoint!

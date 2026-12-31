use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::PathBuf;

use aircheck_corpus::{
    CorpusEvent, iter_records_tolerant, read_manifest, read_records_tolerant,
    replay_session_with_options,
};
use aircheck_wire::{Cea608Channel, Cea608Op, Cea708Command, WireEvent, XdsDecoded};

use crate::common::parser_version;

pub fn run_summary(dir: PathBuf) -> io::Result<()> {
    let manifest = read_manifest(&dir)?;
    let mut iter = iter_records_tolerant(&dir)?;
    let file_size = std::fs::metadata(dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);

    let mut total_records = 0usize;
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ac3_transitions = Vec::new();
    let mut pmt_advisories = Vec::new();
    let mut xds_ratings = Vec::new();
    let mut c608_modes: HashMap<String, usize> = HashMap::new();
    let mut c608_rows: BTreeMap<u8, usize> = BTreeMap::new();
    let mut c708_anchors: BTreeMap<(u8, u8, u8), usize> = BTreeMap::new();
    let mut psip_channels = Vec::new();
    let mut psip_eit_titles = Vec::new();
    let mut caption_samples = Vec::new();

    for item in &mut iter {
        let rec = item?;
        total_records += 1;
        let pts_sec = rec.stream_time.pts_90khz.map(|p| p as f64 / 90_000.0);
        match &rec.event {
            CorpusEvent::SessionStarted { .. } => *counts.entry("session_started").or_default() += 1,
            CorpusEvent::SessionEnded { .. } => *counts.entry("session_ended").or_default() += 1,
            CorpusEvent::TunerTelemetry { .. } => *counts.entry("tuner_telemetry").or_default() += 1,
            CorpusEvent::XdsSilence { .. } => *counts.entry("xds_silence").or_default() += 1,
            CorpusEvent::Wire(we) => match we {
                WireEvent::Discontinuity { .. } => *counts.entry("discontinuity").or_default() += 1,
                WireEvent::PatChanged { .. } => *counts.entry("pat_changed").or_default() += 1,
                WireEvent::PmtChanged { table, .. } => {
                    *counts.entry("pmt_changed").or_default() += 1;
                    let ratings: Vec<String> = table
                        .advisories
                        .iter()
                        .filter_map(|a| a.description.clone())
                        .collect();
                    pmt_advisories.push((
                        pts_sec,
                        table.program_number,
                        if ratings.is_empty() {
                            "ABSENT".to_string()
                        } else {
                            ratings.join(",")
                        },
                    ));
                }
                WireEvent::PsipStt { .. } => *counts.entry("psip_stt").or_default() += 1,
                WireEvent::PsipTvctChanged { table, .. } => {
                    *counts.entry("psip_tvct_changed").or_default() += 1;
                    for ch in &table.channels {
                        psip_channels.push(format!(
                            "{}.{} {} (prog={}, src={})",
                            ch.major_channel,
                            ch.minor_channel,
                            ch.short_name,
                            ch.program_number,
                            ch.source_id
                        ));
                    }
                }
                WireEvent::PsipMgtChanged { .. } => *counts.entry("psip_mgt_changed").or_default() += 1,
                WireEvent::PsipEitChanged { table, .. } => {
                    *counts.entry("psip_eit_changed").or_default() += 1;
                    for ev in &table.events {
                        if let Some(title) = &ev.title {
                            psip_eit_titles.push(format!(
                                "src={} \"{}\" ({}m)",
                                table.source_id,
                                title,
                                ev.length_seconds / 60
                            ));
                        }
                    }
                }
                WireEvent::PsipEttChanged { .. } => *counts.entry("psip_ett_changed").or_default() += 1,
                WireEvent::Scte35Section { .. } => *counts.entry("scte35_section").or_default() += 1,
                WireEvent::XdsPacket(pkt) => {
                    *counts.entry("xds_packet").or_default() += 1;
                    if pkt.checksum_valid {
                        if let XdsDecoded::UsTvRating { rating, .. } = &pkt.decoded {
                            xds_ratings.push((pts_sec, rec.byte_offset, rating.clone()));
                        }
                    }
                }
                WireEvent::Cea608Frame(frame) => {
                    *counts.entry("cea608_frame").or_default() += 1;
                    for op in &frame.ops {
                        match op {
                            Cea608Op::Mode { channel, mode } if *channel == Cea608Channel::Cc1 => {
                                *c608_modes.entry(format!("{mode:?}")).or_default() += 1;
                            }
                            Cea608Op::Pac(pac) if pac.channel == Cea608Channel::Cc1 => {
                                *c608_rows.entry(pac.row).or_default() += 1;
                            }
                            _ => {}
                        }
                    }
                    if caption_samples.len() < 8 && frame.text.len() >= 18 {
                        caption_samples.push(frame.text.clone());
                    }
                }
                WireEvent::Cea708Packet(pkt) => {
                    *counts.entry("cea708_packet").or_default() += 1;
                    for svc in &pkt.services {
                        for cmd in &svc.commands {
                            if let Cea708Command::DefineWindow(w) = cmd {
                                *c708_anchors
                                    .entry((w.window_id, w.anchor_vertical, w.anchor_horizontal))
                                    .or_default() += 1;
                            }
                        }
                    }
                }
                WireEvent::AfdChanged { .. } => *counts.entry("afd_changed").or_default() += 1,
                WireEvent::Ac3HeaderChanged { header, .. } => {
                    *counts.entry("ac3_header_changed").or_default() += 1;
                    ac3_transitions.push((
                        pts_sec,
                        rec.pid.unwrap_or(0),
                        header.layout.clone(),
                        header.bitrate_kbps,
                        header.dialnorm,
                    ));
                }
            },
        }
    }

    println!("=== Corpus Session: {} ===", manifest.session_id);
    println!(
        "Source: {:?} ({}) | Scope: {:?} | Parser: {} | Packets: {} | Events: {} | Size: {:.1} KB",
        manifest.source_kind,
        manifest.source_label,
        manifest.capture_scope,
        manifest.parser_version,
        manifest.packets_seen,
        total_records,
        file_size as f64 / 1024.0
    );
    if let Some(ref f) = manifest.pid_filter {
        println!("PID filter: {f} (tuner_index={:?})", manifest.tuner_index);
    }
    if iter.was_truncated() {
        eprintln!(
            "Warning: truncated tail detected in events.jsonl.zst (recovered {total_records} complete records before tail)."
        );
    }

    println!("\nEvent counts:");
    for (k, v) in &counts {
        println!("  {k:<20} {v}");
    }
    if !psip_channels.is_empty() {
        println!("\nPSIP TVCT channels: {}", psip_channels.join(", "));
    }
    if !psip_eit_titles.is_empty() {
        psip_eit_titles.sort();
        psip_eit_titles.dedup();
        println!(
            "PSIP EIT sample ({} unique): {}",
            psip_eit_titles.len(),
            psip_eit_titles
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    if !pmt_advisories.is_empty() {
        println!("\nPMT 0x87 advisory transitions ({}):", pmt_advisories.len());
        for (pts, prog, r) in pmt_advisories.iter().take(10) {
            println!("  pts={:?} prog={prog} -> {r}", pts.map(|x| format!("{x:.1}s")));
        }
    }
    if !xds_ratings.is_empty() {
        println!(
            "\nXDS 0x01:0x05 US TV rating transitions ({}):",
            xds_ratings.len()
        );
        for (pts, off, r) in xds_ratings.iter().take(20) {
            println!(
                "  off={:.1}MB pts={:?} -> {r}",
                *off as f64 / 1e6,
                pts.map(|x| format!("{x:.1}s"))
            );
        }
    }
    if !ac3_transitions.is_empty() {
        println!("\nAC-3 audio header transitions ({}):", ac3_transitions.len());
        for (pts, pid, layout, br, dn) in ac3_transitions.iter().take(15) {
            println!(
                "  pts={:?} pid={pid:#06x} layout={layout} bitrate={br:?}kbps dialnorm=-{dn}",
                pts.map(|x| format!("{x:.1}s"))
            );
        }
    }
    if !c608_modes.is_empty() || !c608_rows.is_empty() {
        println!("\nEIA-608 modes: {c608_modes:?}");
        println!("EIA-608 rows (1=top..15=bot): {c608_rows:?}");
    }
    if !c708_anchors.is_empty() {
        println!("CEA-708 DefineWindow (win,v,h)->count (top 10):");
        let mut pairs: Vec<_> = c708_anchors.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1));
        for ((w, v, h), cnt) in pairs.into_iter().take(10) {
            println!("  win{w} v={v} h={h} : {cnt}");
        }
    }
    if !caption_samples.is_empty() {
        println!("\nSample EIA-608 text:");
        for s in caption_samples.iter().take(5) {
            println!("  \"{}\"", s);
        }
    }
    Ok(())
}

fn event_kind_name(ev: &CorpusEvent) -> &'static str {
    match ev {
        CorpusEvent::SessionStarted { .. } => "session_started",
        CorpusEvent::SessionEnded { .. } => "session_ended",
        CorpusEvent::TunerTelemetry { .. } => "tuner_telemetry",
        CorpusEvent::XdsSilence { .. } => "xds_silence",
        CorpusEvent::Wire(we) => match we {
            WireEvent::Discontinuity { .. } => "discontinuity",
            WireEvent::PatChanged { .. } => "pat_changed",
            WireEvent::PmtChanged { .. } => "pmt_changed",
            WireEvent::PsipStt { .. } => "psip_stt",
            WireEvent::PsipTvctChanged { .. } => "psip_tvct_changed",
            WireEvent::PsipMgtChanged { .. } => "psip_mgt_changed",
            WireEvent::PsipEitChanged { .. } => "psip_eit_changed",
            WireEvent::PsipEttChanged { .. } => "psip_ett_changed",
            WireEvent::Scte35Section { .. } => "scte35_section",
            WireEvent::XdsPacket(_) => "xds_packet",
            WireEvent::Cea608Frame(_) => "cea608_frame",
            WireEvent::Cea708Packet(_) => "cea708_packet",
            WireEvent::AfdChanged { .. } => "afd_changed",
            WireEvent::Ac3HeaderChanged { .. } => "ac3_header_changed",
        },
    }
}

pub fn run_inspect(dir: PathBuf, kind: Option<String>, limit: usize) -> io::Result<()> {
    let mut iter = iter_records_tolerant(&dir)?;
    let mut printed = 0usize;
    for item in &mut iter {
        let rec = item?;
        let name = event_kind_name(&rec.event);
        if let Some(ref want) = kind {
            if name != want {
                continue;
            }
        }
        let line = serde_json::to_string(&rec)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        println!("{line}");
        printed += 1;
        if printed >= limit {
            break;
        }
    }
    if iter.was_truncated() {
        eprintln!("Warning: truncated tail detected in events.jsonl.zst.");
    }
    Ok(())
}

pub fn run_replay(src: PathBuf, out: PathBuf, overwrite: bool) -> io::Result<()> {
    let stats = replay_session_with_options(&src, &out, parser_version(), overwrite)?;
    println!(
        "Replayed {} records ({} wire events re-decoded, {} changed, {} skipped) -> {}",
        stats.total_records,
        stats.redecoded_wire_events,
        stats.changed_events,
        stats.skipped_wire_events,
        out.display()
    );
    if stats.truncated_input {
        eprintln!("Warning: source corpus had a truncated tail; recovered complete frames only.");
    }
    Ok(())
}

fn fmt_mmss(secs: f64) -> String {
    let total = secs.max(0.0);
    let mins = (total / 60.0).floor() as u64;
    let rem = total - (mins as f64 * 60.0);
    format!("{mins:02}:{rem:05.2}")
}

pub fn run_timeline(
    dir: PathBuf,
    from_sec: Option<f64>,
    to_sec: Option<f64>,
    program_filter: Option<u16>,
    verbose: bool,
) -> io::Result<()> {
    let (records, truncated) = read_records_tolerant(&dir)?;
    if truncated {
        eprintln!("Warning: truncated tail detected in events.jsonl.zst.");
    }

    let base_pts = records
        .iter()
        .filter(|r| program_filter.is_none() || r.program == program_filter)
        .find_map(|r| r.stream_time.pts_90khz);

    let rel_sec = |pts: Option<u64>| -> Option<f64> {
        let (Some(b), Some(p)) = (base_pts, pts) else {
            return None;
        };
        let diff = p.wrapping_sub(b) & 0x1_FFFF_FFFF;
        Some(diff as f64 / 90_000.0)
    };

    let mut cur_608_text = String::new();
    let mut cur_608_mode = String::from("?");
    let mut cur_608_row: Option<u8> = None;
    let mut cur_608_indent: Option<u8> = None;
    let mut cur_608_start: Option<f64> = None;
    let mut last_708_win: Option<(u8, u8, u8)> = None;

    let flush_cue = |text: &mut String,
                     start: &mut Option<f64>,
                     mode: &str,
                     row: Option<u8>,
                     indent: Option<u8>,
                     from: Option<f64>,
                     to: Option<f64>| {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let t = start.unwrap_or(0.0);
            let in_win = from.is_none_or(|f| t >= f) && to.is_none_or(|e| t <= e);
            if in_win {
                println!(
                    "{:>8} ({:>6.1}s)  608 [{mode:<9} r={:<2} i={:<2}]  \"{}\"",
                    fmt_mmss(t),
                    t,
                    row.map(|r| r.to_string()).unwrap_or_else(|| "-".into()),
                    indent.map(|i| i.to_string()).unwrap_or_else(|| "-".into()),
                    trimmed
                );
            }
        }
        text.clear();
        *start = None;
    };

    for rec in &records {
        if let Some(pf) = program_filter {
            if rec.program.is_some() && rec.program != Some(pf) {
                continue;
            }
        }
        let t_opt = rel_sec(rec.stream_time.pts_90khz);
        let in_window = |t: Option<f64>| -> bool {
            match t {
                Some(v) => from_sec.is_none_or(|f| v >= f) && to_sec.is_none_or(|e| v <= e),
                None => from_sec.is_none(),
            }
        };

        match &rec.event {
            CorpusEvent::Wire(WireEvent::PmtChanged { table, .. }) => {
                if in_window(t_opt) {
                    flush_cue(
                        &mut cur_608_text,
                        &mut cur_608_start,
                        &cur_608_mode,
                        cur_608_row,
                        cur_608_indent,
                        from_sec,
                        to_sec,
                    );
                    let adv: Vec<String> = table
                        .advisories
                        .iter()
                        .filter_map(|a| a.description.clone())
                        .collect();
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  PMT  prog={} v={} advisory={}",
                        fmt_mmss(t),
                        t,
                        table.program_number,
                        table.version_number,
                        if adv.is_empty() {
                            "ABSENT".to_string()
                        } else {
                            adv.join(",")
                        }
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::XdsPacket(pkt)) => {
                if in_window(t_opt) {
                    flush_cue(
                        &mut cur_608_text,
                        &mut cur_608_start,
                        &cur_608_mode,
                        cur_608_row,
                        cur_608_indent,
                        from_sec,
                        to_sec,
                    );
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  XDS  {:02x}:{:02x} ok={} {:?} raw={:02x?}",
                        fmt_mmss(t),
                        t,
                        pkt.class,
                        pkt.packet_type,
                        pkt.checksum_valid,
                        pkt.decoded,
                        pkt.raw
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::Ac3HeaderChanged { header, .. }) => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  AC3  pid={:#06x} {} {:?}kbps dialnorm=-{}",
                        fmt_mmss(t),
                        t,
                        rec.pid.unwrap_or(0),
                        header.layout,
                        header.bitrate_kbps,
                        header.dialnorm
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::AfdChanged {
                active_format_flag,
                active_format,
                ..
            }) => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  AFD  flag={active_format_flag} code={active_format:?}",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::Cea608Frame(frame)) => {
                for op in &frame.ops {
                    match op {
                        Cea608Op::Mode { channel, mode } if *channel == Cea608Channel::Cc1 => {
                            let new_mode = format!("{mode:?}");
                            if new_mode != cur_608_mode {
                                flush_cue(
                                    &mut cur_608_text,
                                    &mut cur_608_start,
                                    &cur_608_mode,
                                    cur_608_row,
                                    cur_608_indent,
                                    from_sec,
                                    to_sec,
                                );
                                cur_608_mode = new_mode;
                            }
                        }
                        Cea608Op::Pac(pac) if pac.channel == Cea608Channel::Cc1 => {
                            if cur_608_row != Some(pac.row) && !cur_608_text.is_empty() {
                                cur_608_text.push_str(" / ");
                            }
                            cur_608_row = Some(pac.row);
                            cur_608_indent = pac.indent;
                        }
                        Cea608Op::Text { channel, text } if *channel == Cea608Channel::Cc1 => {
                            if cur_608_start.is_none() {
                                cur_608_start = t_opt;
                            }
                            cur_608_text.push_str(text);
                        }
                        Cea608Op::EndOfCaption { channel } | Cea608Op::CarriageReturn { channel }
                            if *channel == Cea608Channel::Cc1 =>
                        {
                            flush_cue(
                                &mut cur_608_text,
                                &mut cur_608_start,
                                &cur_608_mode,
                                cur_608_row,
                                cur_608_indent,
                                from_sec,
                                to_sec,
                            );
                        }
                        Cea608Op::EraseDisplayedMemory { channel } if verbose => {
                            if in_window(t_opt) {
                                let t = t_opt.unwrap_or(0.0);
                                println!("{:>8} ({:>6.1}s)  608  [EDM {:?}]", fmt_mmss(t), t, channel);
                            }
                        }
                        _ => {}
                    }
                }
            }
            CorpusEvent::Wire(WireEvent::Cea708Packet(pkt)) if verbose => {
                if in_window(t_opt) {
                    for svc in &pkt.services {
                        for cmd in &svc.commands {
                            if let Cea708Command::DefineWindow(w) = cmd {
                                let key = (w.window_id, w.anchor_vertical, w.anchor_horizontal);
                                if last_708_win != Some(key) {
                                    last_708_win = Some(key);
                                    let t = t_opt.unwrap_or(0.0);
                                    println!(
                                        "{:>8} ({:>6.1}s)  708  DefineWindow win={} v={} h={} anchor={} rows={} cols={} vis={}",
                                        fmt_mmss(t),
                                        t,
                                        w.window_id,
                                        w.anchor_vertical,
                                        w.anchor_horizontal,
                                        w.anchor_id,
                                        w.row_count,
                                        w.col_count,
                                        w.visible
                                    );
                                }
                            }
                        }
                    }
                }
            }
            CorpusEvent::Wire(WireEvent::Discontinuity { kind, detail, .. }) if verbose => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!("{:>8} ({:>6.1}s)  DISC {:?}: {detail}", fmt_mmss(t), t, kind);
                }
            }
            CorpusEvent::XdsSilence {
                program,
                silent_seconds,
            } => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  XDS_SILENCE prog={program} silent={silent_seconds}s",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            _ => {}
        }
    }
    flush_cue(
        &mut cur_608_text,
        &mut cur_608_start,
        &cur_608_mode,
        cur_608_row,
        cur_608_indent,
        from_sec,
        to_sec,
    );
    Ok(())
}

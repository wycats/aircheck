use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::PathBuf;

use aircheck_corpus::{
    CorpusEvent, iter_records_tolerant, read_manifest, replay_session_with_options,
};
use aircheck_wire::{
    Cea608Channel, Cea608Mode, Cea608Op, Cea708Command, WireEvent, XdsDecoded, pts_delta_secs,
};

use crate::common::parser_version;

#[derive(Default)]
struct ProgramSummary {
    xds_ratings: Vec<(Option<f64>, u64, String)>,
    xds_silences: usize,
    xds_resumes: usize,
    afd_transitions: Vec<(Option<f64>, bool, Option<u8>)>,
    ac3_transitions: Vec<(Option<f64>, u16, String, Option<u16>, u8, &'static str)>,
    c608_modes: BTreeMap<String, usize>,
    c608_rows: BTreeMap<u8, usize>,
    c708_anchors: BTreeMap<(u8, u8, u8), usize>,
    caption_samples: Vec<String>,
}

fn rel_pts_for_program(
    base_by_prog: &mut HashMap<u16, u64>,
    global_base: &mut Option<u64>,
    program: Option<u16>,
    pts: Option<u64>,
) -> Option<f64> {
    let p = pts?;
    let base = match program {
        Some(prog) => *base_by_prog.entry(prog).or_insert(p),
        None => *global_base.get_or_insert(p),
    };
    if global_base.is_none() {
        *global_base = Some(p);
    }
    Some(pts_delta_secs(base, p))
}

pub fn run_summary(dir: PathBuf) -> io::Result<()> {
    let manifest = read_manifest(&dir)?;
    let mut iter = iter_records_tolerant(&dir)?;
    let file_size = std::fs::metadata(dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);

    let mut total_records = 0usize;
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut base_by_prog: HashMap<u16, u64> = HashMap::new();
    let mut global_base: Option<u64> = None;

    let mut pmt_advisories = Vec::new();
    let mut psip_channels = Vec::new();
    let mut tvct_labels: BTreeMap<u16, String> = BTreeMap::new();
    let mut psip_eit_titles = Vec::new();
    let mut programs: BTreeMap<u16, ProgramSummary> = BTreeMap::new();

    for item in &mut iter {
        let rec = item?;
        total_records += 1;
        let rel_sec = rel_pts_for_program(
            &mut base_by_prog,
            &mut global_base,
            rec.program,
            rec.stream_time.pts_90khz,
        );
        match &rec.event {
            CorpusEvent::SessionStarted { .. } => {
                *counts.entry("session_started").or_default() += 1
            }
            CorpusEvent::SessionEnded { .. } => *counts.entry("session_ended").or_default() += 1,
            CorpusEvent::TunerTelemetry { .. } => {
                *counts.entry("tuner_telemetry").or_default() += 1
            }
            CorpusEvent::XdsSilence { program, .. } => {
                *counts.entry("xds_silence").or_default() += 1;
                programs.entry(*program).or_default().xds_silences += 1;
            }
            CorpusEvent::XdsResumed { program, .. } => {
                *counts.entry("xds_resumed").or_default() += 1;
                programs.entry(*program).or_default().xds_resumes += 1;
            }
            CorpusEvent::Wire(we) => match we {
                WireEvent::Discontinuity { .. } => {
                    *counts.entry("discontinuity").or_default() += 1
                }
                WireEvent::PatChanged { .. } => *counts.entry("pat_changed").or_default() += 1,
                WireEvent::PmtChanged { table, .. } => {
                    *counts.entry("pmt_changed").or_default() += 1;
                    let ratings: Vec<String> = table
                        .advisories
                        .iter()
                        .filter_map(|a| a.description.clone())
                        .collect();
                    pmt_advisories.push((
                        rel_sec,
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
                        tvct_labels.insert(
                            ch.program_number,
                            format!("{}.{} {}", ch.major_channel, ch.minor_channel, ch.short_name),
                        );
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
                WireEvent::PsipMgtChanged { .. } => {
                    *counts.entry("psip_mgt_changed").or_default() += 1
                }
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
                WireEvent::PsipEttChanged { .. } => {
                    *counts.entry("psip_ett_changed").or_default() += 1
                }
                WireEvent::Scte35Section { .. } => {
                    *counts.entry("scte35_section").or_default() += 1
                }
                WireEvent::XdsPacket(pkt) => {
                    *counts.entry("xds_packet").or_default() += 1;
                    if pkt.checksum_valid {
                        if let XdsDecoded::UsTvRating { rating, .. } = &pkt.decoded {
                            let ps = programs.entry(rec.program.unwrap_or(0)).or_default();
                            ps.xds_ratings
                                .push((rel_sec, rec.byte_offset, rating.clone()));
                        }
                    }
                }
                WireEvent::Cea608Frame(frame) => {
                    *counts.entry("cea608_frame").or_default() += 1;
                    let ps = programs.entry(rec.program.unwrap_or(0)).or_default();
                    for op in &frame.ops {
                        match op {
                            Cea608Op::Mode { channel, mode } if *channel == Cea608Channel::Cc1 => {
                                *ps.c608_modes.entry(format!("{mode:?}")).or_default() += 1;
                            }
                            Cea608Op::Pac(pac) if pac.channel == Cea608Channel::Cc1 => {
                                *ps.c608_rows.entry(pac.row).or_default() += 1;
                            }
                            _ => {}
                        }
                    }
                    if ps.caption_samples.len() < 5 && frame.text.len() >= 18 {
                        ps.caption_samples.push(frame.text.clone());
                    }
                }
                WireEvent::Cea708Packet(pkt) => {
                    *counts.entry("cea708_packet").or_default() += 1;
                    let ps = programs.entry(rec.program.unwrap_or(0)).or_default();
                    for svc in &pkt.services {
                        for cmd in &svc.commands {
                            if let Cea708Command::DefineWindow(w) = cmd {
                                *ps.c708_anchors
                                    .entry((w.window_id, w.anchor_vertical, w.anchor_horizontal))
                                    .or_default() += 1;
                            }
                        }
                    }
                }
                WireEvent::AfdChanged {
                    active_format_flag,
                    active_format,
                    ..
                } => {
                    *counts.entry("afd_changed").or_default() += 1;
                    let ps = programs.entry(rec.program.unwrap_or(0)).or_default();
                    ps.afd_transitions
                        .push((rel_sec, *active_format_flag, *active_format));
                }
                WireEvent::Ac3HeaderChanged { header, .. } => {
                    *counts.entry("ac3_header_changed").or_default() += 1;
                    let ps = programs.entry(rec.program.unwrap_or(0)).or_default();
                    ps.ac3_transitions.push((
                        rel_sec,
                        rec.pid.unwrap_or(0),
                        header.layout.clone(),
                        header.bitrate_kbps,
                        header.dialnorm,
                        header.bsmod_label(),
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
        psip_channels.sort();
        psip_channels.dedup();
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
        for (pts, prog, r) in pmt_advisories.iter().take(15) {
            println!(
                "  t={:<8} prog={prog} -> {r}",
                pts.map(|x| format!("{x:.1}s")).unwrap_or_else(|| "-".into())
            );
        }
    }

    for (prog, ps) in &programs {
        let heading = match tvct_labels.get(prog) {
            Some(label) => format!("Program {prog} ({label})"),
            None => format!("Program {prog}"),
        };
        println!("\n--- {heading} ---");

        if !ps.xds_ratings.is_empty() || ps.xds_silences > 0 || ps.xds_resumes > 0 {
            println!(
                "  XDS 0x01:0x05 US TV rating transitions ({}, silence={}, resumed={}):",
                ps.xds_ratings.len(),
                ps.xds_silences,
                ps.xds_resumes
            );
            for (pts, off, r) in ps.xds_ratings.iter().take(20) {
                println!(
                    "    off={:.1}MB t={:<8} -> {r}",
                    *off as f64 / 1e6,
                    pts.map(|x| format!("{x:.1}s")).unwrap_or_else(|| "-".into())
                );
            }
        }
        if !ps.afd_transitions.is_empty() {
            println!("  DTG1 AFD transitions ({}):", ps.afd_transitions.len());
            for (pts, flag, code) in ps.afd_transitions.iter().take(10) {
                println!(
                    "    t={:<8} flag={flag} code={code:?}",
                    pts.map(|x| format!("{x:.1}s")).unwrap_or_else(|| "-".into())
                );
            }
        }
        if !ps.ac3_transitions.is_empty() {
            println!("  AC-3 transitions ({}):", ps.ac3_transitions.len());
            for (pts, pid, layout, br, dn, bsmod) in ps.ac3_transitions.iter().take(10) {
                println!(
                    "    t={:<8} pid={pid:#06x} layout={layout} bitrate={br:?}kbps dialnorm=-{dn} mode={bsmod}",
                    pts.map(|x| format!("{x:.1}s")).unwrap_or_else(|| "-".into())
                );
            }
        }
        if !ps.c608_modes.is_empty() || !ps.c608_rows.is_empty() {
            println!("  EIA-608 CC1 modes: {:?}", ps.c608_modes);
            println!("  EIA-608 CC1 rows (1=top..15=bot): {:?}", ps.c608_rows);
        }
        if !ps.c708_anchors.is_empty() {
            println!("  CEA-708 DefineWindow (win,v,h)->count (top 6):");
            let mut pairs: Vec<_> = ps.c708_anchors.iter().collect();
            pairs.sort_by(|a, b| b.1.cmp(a.1));
            for ((w, v, h), cnt) in pairs.into_iter().take(6) {
                println!("    win{w} v={v} h={h} : {cnt}");
            }
        }
        if !ps.caption_samples.is_empty() {
            println!("  Sample EIA-608 text:");
            for s in ps.caption_samples.iter().take(3) {
                println!("    \"{s}\"");
            }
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
        CorpusEvent::XdsResumed { .. } => "xds_resumed",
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
    let sign = if secs < 0.0 { "-" } else { "" };
    let total = secs.abs();
    let mins = (total / 60.0).floor() as u64;
    let rem = total - (mins as f64 * 60.0);
    format!("{sign}{mins:02}:{rem:05.2}")
}

#[derive(Default)]
struct Cue608State {
    mode: Option<Cea608Mode>,
    row: Option<u8>,
    indent: Option<u8>,
    text: String,
    start_t: Option<f64>,
}

impl Cue608State {
    fn is_pop_on(&self) -> bool {
        self.mode == Some(Cea608Mode::PopOn)
    }

    fn mode_label(&self) -> String {
        match self.mode {
            Some(m) => format!("{m:?}"),
            None => "?".to_string(),
        }
    }

    fn flush(
        &mut self,
        stamp_t: Option<f64>,
        prog_prefix: &str,
        from: Option<f64>,
        to: Option<f64>,
    ) {
        let trimmed = self.text.trim();
        if !trimmed.is_empty() {
            let t = stamp_t.or(self.start_t).unwrap_or(0.0);
            let in_win = from.is_none_or(|f| t >= f) && to.is_none_or(|e| t <= e);
            if in_win {
                println!(
                    "{:>9} ({:>6.1}s)  {prog_prefix}608 [{:<9} r={:<2} i={:<2}]  \"{trimmed}\"",
                    fmt_mmss(t),
                    t,
                    self.mode_label(),
                    self.row
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "-".into()),
                    self.indent
                        .map(|i| i.to_string())
                        .unwrap_or_else(|| "-".into()),
                );
            }
        }
        self.text.clear();
        self.start_t = None;
    }
}

pub fn run_timeline(
    dir: PathBuf,
    from_sec: Option<f64>,
    to_sec: Option<f64>,
    program_filter: Option<u16>,
    verbose: bool,
) -> io::Result<()> {
    let mut iter = iter_records_tolerant(&dir)?;
    let show_prog_prefix = program_filter.is_none();

    let mut base_by_prog: HashMap<u16, u64> = HashMap::new();
    let mut global_base: Option<u64> = None;
    let mut cues_by_prog: BTreeMap<u16, Cue608State> = BTreeMap::new();
    let mut last_708_by_prog: HashMap<u16, (u8, u8, u8)> = HashMap::new();

    let make_prefix = |prog: Option<u16>| -> String {
        if !show_prog_prefix {
            return String::new();
        }
        match prog {
            Some(p) => format!("p{p:<3} "),
            None => "---- ".to_string(),
        }
    };

    let in_window = |t: Option<f64>| -> bool {
        match t {
            Some(v) => from_sec.is_none_or(|f| v >= f) && to_sec.is_none_or(|e| v <= e),
            None => from_sec.is_none(),
        }
    };

    for item in &mut iter {
        let rec = item?;
        if let Some(pf) = program_filter {
            if rec.program.is_some() && rec.program != Some(pf) {
                continue;
            }
        }
        let prog_key = rec.program.unwrap_or(0);
        let ptag = make_prefix(rec.program);
        let t_opt = rel_pts_for_program(
            &mut base_by_prog,
            &mut global_base,
            rec.program,
            rec.stream_time.pts_90khz,
        );

        match &rec.event {
            CorpusEvent::Wire(WireEvent::PmtChanged { table, .. }) => {
                if in_window(t_opt) {
                    if let Some(cue) = cues_by_prog.get_mut(&table.program_number) {
                        if !cue.is_pop_on() {
                            cue.flush(cue.start_t.or(t_opt), &ptag, from_sec, to_sec);
                        }
                    }
                    let adv: Vec<String> = table
                        .advisories
                        .iter()
                        .filter_map(|a| a.description.clone())
                        .collect();
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>9} ({:>6.1}s)  {ptag}PMT  prog={} v={} advisory={}",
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
                    if let Some(cue) = cues_by_prog.get_mut(&prog_key) {
                        if !cue.is_pop_on() {
                            cue.flush(cue.start_t.or(t_opt), &ptag, from_sec, to_sec);
                        }
                    }
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>9} ({:>6.1}s)  {ptag}XDS  {:02x}:{:02x} ok={} {:?} raw={:02x?}",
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
                        "{:>9} ({:>6.1}s)  {ptag}AC3  pid={:#06x} {} {:?}kbps dialnorm=-{} mode={}",
                        fmt_mmss(t),
                        t,
                        rec.pid.unwrap_or(0),
                        header.layout,
                        header.bitrate_kbps,
                        header.dialnorm,
                        header.bsmod_label()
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
                        "{:>9} ({:>6.1}s)  {ptag}AFD  flag={active_format_flag} code={active_format:?}",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::Cea608Frame(frame)) => {
                let cue = cues_by_prog.entry(prog_key).or_default();
                for op in &frame.ops {
                    match op {
                        Cea608Op::Mode { channel, mode } if *channel == Cea608Channel::Cc1 => {
                            if cue.mode != Some(*mode) {
                                if !cue.text.is_empty() {
                                    cue.flush(cue.start_t.or(t_opt), &ptag, from_sec, to_sec);
                                }
                                cue.mode = Some(*mode);
                            }
                        }
                        Cea608Op::EraseNonDisplayedMemory { channel }
                            if *channel == Cea608Channel::Cc1 =>
                        {
                            // Discard any unflipped PopOn off-screen memory so stale cues
                            // never merge into the next PopOn caption.
                            if cue.is_pop_on() {
                                cue.text.clear();
                                cue.start_t = None;
                            }
                        }
                        Cea608Op::Pac(pac) if pac.channel == Cea608Channel::Cc1 => {
                            if cue.row != Some(pac.row)
                                && !cue.text.is_empty()
                                && !cue.text.ends_with(" / ")
                            {
                                cue.text.push_str(" / ");
                            }
                            cue.row = Some(pac.row);
                            cue.indent = pac.indent;
                        }
                        Cea608Op::Text { channel, text } if *channel == Cea608Channel::Cc1 => {
                            if cue.start_t.is_none() {
                                cue.start_t = t_opt;
                            }
                            cue.text.push_str(text);
                        }
                        Cea608Op::EndOfCaption { channel } if *channel == Cea608Channel::Cc1 => {
                            // PopOn cues appear on screen at EndOfCaption (EOC), not when
                            // pre-buffered off-screen seconds earlier.
                            let stamp = t_opt.or(cue.start_t);
                            cue.flush(stamp, &ptag, from_sec, to_sec);
                        }
                        Cea608Op::CarriageReturn { channel } if *channel == Cea608Channel::Cc1 => {
                            let stamp = cue.start_t.or(t_opt);
                            cue.flush(stamp, &ptag, from_sec, to_sec);
                        }
                        Cea608Op::EraseDisplayedMemory { channel } if verbose => {
                            if in_window(t_opt) {
                                let t = t_opt.unwrap_or(0.0);
                                println!(
                                    "{:>9} ({:>6.1}s)  {ptag}608  [EDM {channel:?}]",
                                    fmt_mmss(t),
                                    t
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            CorpusEvent::Wire(WireEvent::Cea708Packet(pkt)) if verbose => {
                if in_window(t_opt) {
                    let last_win = last_708_by_prog.entry(prog_key);
                    let mut cur_last = match last_win {
                        std::collections::hash_map::Entry::Occupied(ref o) => Some(*o.get()),
                        std::collections::hash_map::Entry::Vacant(_) => None,
                    };
                    for svc in &pkt.services {
                        for cmd in &svc.commands {
                            if let Cea708Command::DefineWindow(w) = cmd {
                                let key = (w.window_id, w.anchor_vertical, w.anchor_horizontal);
                                if cur_last != Some(key) {
                                    cur_last = Some(key);
                                    last_708_by_prog.insert(prog_key, key);
                                    let t = t_opt.unwrap_or(0.0);
                                    println!(
                                        "{:>9} ({:>6.1}s)  {ptag}708  DefineWindow win={} v={} h={} anchor={} rows={} cols={} vis={}",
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
            CorpusEvent::Wire(WireEvent::Discontinuity { kind, detail, .. }) => {
                if let Some(p) = rec.program {
                    if let Some(cue) = cues_by_prog.get_mut(&p) {
                        cue.flush(cue.start_t.or(t_opt), &ptag, from_sec, to_sec);
                    }
                } else {
                    for (&p, cue) in &mut cues_by_prog {
                        let pfx = make_prefix(Some(p));
                        cue.flush(cue.start_t.or(t_opt), &pfx, from_sec, to_sec);
                    }
                }
                if verbose && in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>9} ({:>6.1}s)  {ptag}DISC {:?}: {detail}",
                        fmt_mmss(t),
                        t,
                        kind
                    );
                }
            }
            CorpusEvent::XdsSilence {
                program,
                silent_seconds,
                last_vchip_pts_90khz,
            } => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    let since = last_vchip_pts_90khz
                        .and_then(|lp| {
                            rel_pts_for_program(&mut base_by_prog, &mut global_base, Some(*program), Some(lp))
                        })
                        .map(|s| format!(" since={s:.1}s"))
                        .unwrap_or_default();
                    println!(
                        "{:>9} ({:>6.1}s)  {ptag}XDS_SILENCE prog={program} silent={silent_seconds}s{since}",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            CorpusEvent::XdsResumed {
                program,
                silent_seconds,
                last_vchip_pts_90khz,
            } => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    let since = last_vchip_pts_90khz
                        .and_then(|lp| {
                            rel_pts_for_program(&mut base_by_prog, &mut global_base, Some(*program), Some(lp))
                        })
                        .map(|s| format!(" gap={s:.1}s..{t:.1}s"))
                        .unwrap_or_default();
                    println!(
                        "{:>9} ({:>6.1}s)  {ptag}XDS_RESUMED prog={program} silent={silent_seconds}s{since}",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            _ => {}
        }
    }

    for (&p, cue) in &mut cues_by_prog {
        let pfx = make_prefix(Some(p));
        cue.flush(cue.start_t, &pfx, from_sec, to_sec);
    }

    if iter.was_truncated() {
        eprintln!("Warning: truncated tail detected in events.jsonl.zst.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt_mmss_formats_positive_and_negative_deltas() {
        assert_eq!(fmt_mmss(0.0), "00:00.00");
        assert_eq!(fmt_mmss(65.25), "01:05.25");
        assert_eq!(fmt_mmss(-0.03), "-00:00.03");
        assert_eq!(fmt_mmss(-65.5), "-01:05.50");
    }

    #[test]
    fn rel_pts_is_per_program_and_signed() {
        let mut by_prog = HashMap::new();
        let mut global = None;
        // Program 3 starts at PTS 900_000 (10s), Program 4 starts at PTS 450_000 (5s)
        assert_eq!(
            rel_pts_for_program(&mut by_prog, &mut global, Some(3), Some(900_000)),
            Some(0.0)
        );
        // Program 4 has its own base PTS so it does NOT wrap around against Program 3's base!
        assert_eq!(
            rel_pts_for_program(&mut by_prog, &mut global, Some(4), Some(450_000)),
            Some(0.0)
        );
        // Slightly earlier PTS on Program 3 (e.g. audio frame -100ms) yields -0.1s, never +26.5h
        let neg = rel_pts_for_program(&mut by_prog, &mut global, Some(3), Some(891_000)).unwrap();
        assert!((neg - (-0.1)).abs() < 1e-6);
    }
}

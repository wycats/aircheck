---
stage: idea
---

# Broadcast Truth Signals & Accurate Recording

## Lived Snag

North American ATSC 1.0 broadcasts lack Europe's live DVB-EIT "Running Status" trigger. Static cloud EPG feeds (Gracenote/TMS) and local station `PMT 0x87` automation both drift when live sports run over or an affiliate swaps in breaking local news, causing DVRs to record the wrong show or clip the ending.

## Core Conceptual Split

Treat EPG/PSIP schedule data as a **prior**, never ground truth, and fuse it with **in-band upstream observations** (`XDS 0x01:0x05`, caption mode/casing, caption geometry, AC-3 layout transitions, and lightweight caption text markers).

## Rough Direction

Build a streaming state machine over the structured event stream defined by the metadata corpus collector: classify what is *actually* airing on a channel in real time (show vs. commercial break vs. live sports overrun vs. local news preemption), emit structured broadcast-state transitions, and expose hooks that allow a DVR scheduler to extend an active recording or reschedule a preempted episode automatically.

## Open Questions for a Future Stage 1 Proposal

- Which combinations of signals (`XDS`, AC-3 `acmod`/`dialnorm`, `DTG1` AFD, caption mode) generalize cleanly across different US networks and syndicators beyond a single ABC affiliate?
- How reliably can break-exit transitions be snapped to the exact return-from-commercial frame without decoding MPEG-2 video?
- What is the cleanest confidence/state-machine model so brief rated promos inside commercial breaks never trigger false show-start transitions?

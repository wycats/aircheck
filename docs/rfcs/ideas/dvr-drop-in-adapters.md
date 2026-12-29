---
stage: idea
---

# DVR & Media-Server Drop-In Adapters

## Lived Snag

Building a full replacement DVR UI and playback stack from scratch is a large multi-month commitment, yet existing DVRs (Channels DVR, Plex, Jellyfin, Emby) already handle storage, playback apps, and remotes while doing poorly at lightweight commercial detection, live overrun handling, and local guide enrichment.

## Core Conceptual Split

Keep `aircheck`'s core broadcast observation and truth engine independent of any particular DVR, and integrate incrementally through **thin drop-in adapters** speaking standard or existing DVR interfaces.

## Rough Direction

Explore three staged integration surfaces once the corpus and truth engine mature:

1. **Commercial-marker push / EDL adapter** — publish structural commercial cuts directly into Channels DVR (`/dvr/files/{id}/comskip/edit` or `.edl`) to replace full-video Comskip.
2. **Enriched XMLTV guide endpoint** — fuse free OTA PSIP `EIT/ETT` with optional upstream guide metadata.
3. **Transparent HDHomeRun / M3U tuner proxy** — share a single physical RF tuner so an existing DVR receives the program stream while `aircheck` observes the full RF multiplex live with zero extra tuner contention.

## Open Questions for a Future Stage 1 Proposal

- What exact JSON schema does Channels DVR's `/dvr/files/{id}/comskip/edit` endpoint expect, and how stable is it across server updates?
- Does a transparent HDHomeRun proxy introduce measurable latency or disrupt UDP `65001` discovery across LAN clients?
- Which adapter delivers the highest real-world reliability gain first with the smallest operational surface?

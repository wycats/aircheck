# Architecture & Reference Canon

This directory holds the present-tense architectural truth, verified ATSC 1.0 protocol references, and empirically validated broadcast-signal invariants for `aircheck`. Every document here describes what is verified or built today ("the system does…"), while tactical observations live in [`docs/per/`](../per/README.md) and rationale, alternatives, and in-flight designs live in [`docs/rfcs/`](../rfcs/README.md).

## Documents

- [ATSC 1.0 Wire Baseline](atsc-wire-baseline.md) — Verified North American ATSC 1.0 MPEG-TS, PSIP, PMT, XDS, EIA-608, CEA-708, and HDHomeRun low-level tuner interfaces, plus wire-parsing invariants.
- [Broadcast Signal Invariants](broadcast-signal-invariants.md) — Living, tier-classified specification of verified North American ATSC 1.0 broadcast signal behaviors, boundary conditions, falsified hypotheses, and active multi-tower falsification tests.
- [Invariant Authoring & Colleague-Validation Guide](invariant-authoring-guide.md) — How new empirical observations are promoted from `docs/per/` into canon, pressure-tested via adversarial colleague review, updated as multi-tower data arrives, or archived when falsified.
